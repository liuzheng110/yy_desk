<script setup lang="ts">
import { computed, onActivated, onDeactivated, ref, watch } from "vue";
import BaseButton from "@/components/ui/BaseButton.vue";
import { backend, type PortProcess, type PortStopResult, type TestRun } from "@/lib/backend";
import { toErrorMessage } from "@/lib/errors";

const isDesktop = typeof window.__TAURI_INTERNALS__ !== "undefined";
type ScanGroup = "managed" | "system";
interface Snapshot {
  rows: PortProcess[];
  runs: TestRun[];
  time: number;
  stale?: boolean;
}
const snapshots = ref<Partial<Record<ScanGroup, Snapshot>>>({});
const query = ref("");
const scope = ref("managed");
const scopes = [
  { id: "managed", label: "我的测试端口" },
  { id: "mine", label: "我的服务" },
  { id: "development", label: "疑似开发服务" },
  { id: "all", label: "全部进程" },
];
const protocol = ref("all");
const autoRefresh = ref(true);
const loading = ref(false);
const stopping = ref(false);
const tagging = ref(false);
const busy = computed(() => loading.value || stopping.value || tagging.value);
const error = ref("");
const group = computed<ScanGroup>(() => (scope.value === "managed" ? "managed" : "system"));
const snapshot = computed(() => snapshots.value[group.value]);
const processes = computed(() => snapshot.value?.rows ?? []);
const runs = computed(() => snapshot.value?.runs ?? []);
const updatedAt = computed(() => (snapshot.value ? new Date(snapshot.value.time).toLocaleTimeString() : ""));
const selected = ref<string[]>([]);
const results = ref<PortStopResult[]>([]);
let active = false;
const refreshInterval = 10_000;
let timer: ReturnType<typeof setInterval> | undefined;

const identity = (row: PortProcess) => `${row.pid}:${row.started_at}`;
const visible = computed(() => {
  const needle = query.value.trim().toLowerCase();
  return processes.value.filter((row) => {
    if (scope.value === "managed" && runs.value.some((run) => run.id === row.test_id)) return false;
    if (scope.value !== "managed" && row.my_service !== (scope.value === "mine")) return false;
    if (scope.value === "development" && !row.development) return false;
    const endpoints = row.endpoints.filter(
      (endpoint) => protocol.value === "all" || endpoint.protocol === protocol.value,
    );
    if (!endpoints.length) return false;
    if (!needle) return true;
    if (/^\d+$/.test(needle)) return row.pid === Number(needle) || endpoints.some((e) => e.port === Number(needle));
    return [
      row.name,
      row.test_name ?? "",
      row.executable,
      row.command_line,
      row.project_path ?? "",
      ...endpoints.map((e) => e.address),
    ].some((value) => value.toLowerCase().includes(needle));
  });
});
const visibleRuns = computed(() =>
  runs.value.filter((run) => {
    const rows = processes.value.filter((row) => row.test_id === run.id);
    const endpoints = rows.flatMap(shownEndpoints);
    if (protocol.value !== "all" && !endpoints.length) return false;
    const needle = query.value.trim().toLowerCase();
    if (!needle) return true;
    if (/^\d+$/.test(needle))
      return rows.some((row) => row.pid === Number(needle)) || endpoints.some((e) => e.port === Number(needle));
    return [
      run.name,
      run.project,
      run.cwd,
      ...rows.flatMap((row) => [row.name, row.executable]),
      ...endpoints.map((e) => e.address),
    ].some((v) => v.toLowerCase().includes(needle));
  }),
);
function runRows(run: TestRun) {
  return processes.value.filter((row) => row.test_id === run.id && shownEndpoints(row).length);
}
const selectedRows = computed(() => visible.value.filter((row) => selected.value.includes(identity(row))));
const endpointCount = computed(() => visible.value.reduce((sum, row) => sum + shownEndpoints(row).length, 0));
const tagScope = computed(() => scope.value !== "managed");
const stoppableSelection = computed(() => selectedRows.value.filter((row) => !row.protected_reason));
const tagSelection = computed(() => selectedRows.value.filter((row) => row.service_key));
function selectable(row: PortProcess) {
  return !row.protected_reason || (tagScope.value && !!row.service_key);
}
const selectableRows = computed(() => visible.value.filter(selectable));
const allVisibleSelected = computed(
  () => selectableRows.value.length > 0 && selectableRows.value.every((row) => selected.value.includes(identity(row))),
);

function shownEndpoints(row: PortProcess) {
  return row.endpoints.filter((e) => protocol.value === "all" || e.protocol === protocol.value);
}

watch(visible, (rows) => {
  const keys = new Set(rows.map(identity));
  selected.value = selected.value.filter((key) => keys.has(key));
});

watch(scope, () => {
  selected.value = [];
  results.value = [];
  error.value = "";
  refreshIfStale();
});

function selectVisible() {
  const keys = new Set(selectableRows.value.map(identity));
  selected.value = allVisibleSelected.value
    ? selected.value.filter((key) => !keys.has(key))
    : [...new Set([...selected.value, ...keys])];
}

async function refresh() {
  if (!isDesktop || busy.value || !active || document.hidden) return;
  const requested = group.value;
  loading.value = true;
  error.value = "";
  try {
    const managed = requested === "managed";
    const [rows, services] = await Promise.all([
      backend.scanLocalPorts(managed),
      managed ? backend.listTestRuns() : Promise.resolve([]),
    ]);
    snapshots.value[requested] = { rows, runs: services, time: Date.now() };
    if (group.value === requested) {
      const valid = new Set(rows.filter(selectable).map(identity));
      selected.value = selected.value.filter((key) => valid.has(key));
    }
  } catch (cause) {
    if (group.value === requested) error.value = toErrorMessage(cause);
  } finally {
    loading.value = false;
    if (group.value !== requested) refreshIfStale();
  }
}

async function stopRun(run: TestRun) {
  if (busy.value) return;
  stopping.value = true;
  try {
    await backend.stopTestRun(run.id);
  } catch (cause) {
    error.value = toErrorMessage(cause);
    return;
  } finally {
    stopping.value = false;
  }
  invalidateSnapshots();
  await refresh();
}

async function stop(rows: PortProcess[]) {
  if (loading.value || stopping.value || !rows.length) return;
  stopping.value = true;
  error.value = "";
  results.value = [];
  try {
    results.value = await backend.stopPortProcesses(rows.map(({ pid, started_at }) => ({ pid, started_at })));
    const stopped = new Set(results.value.filter((result) => result.stopped).map((result) => result.pid));
    selected.value = selected.value.filter((key) => !rows.some((row) => stopped.has(row.pid) && identity(row) === key));
  } catch (cause) {
    error.value = toErrorMessage(cause);
  } finally {
    stopping.value = false;
  }
  // Preserve a stop error if the subsequent scan succeeds.
  invalidateSnapshots();
  const stopError = error.value;
  await refresh();
  if (stopError) error.value = [stopError, error.value].filter(Boolean).join("；");
}

async function tag(rows: PortProcess[]) {
  if (busy.value) return;
  const keys = new Set(rows.flatMap((row) => (row.service_key ? [row.service_key] : [])));
  if (!keys.size) return;
  const added = scope.value !== "mine";
  tagging.value = true;
  error.value = "";
  results.value = [];
  try {
    await backend.setMyPortServices([...keys], added);
    for (const row of processes.value) {
      if (row.service_key && keys.has(row.service_key)) row.my_service = added;
    }
  } catch (cause) {
    error.value = toErrorMessage(cause);
  } finally {
    tagging.value = false;
  }
}

function protectedLabel(row: PortProcess) {
  if (row.protected_reason.includes("Windows")) return "系统进程 / 服务，禁止停止";
  if (row.protected_reason.includes("parent")) return "应用自身或父进程，禁止停止";
  return "进程信息不可用，请刷新或检查权限";
}

function invalidateSnapshots() {
  for (const cached of Object.values(snapshots.value)) cached.stale = true;
}

function refreshIfStale() {
  if (!snapshot.value || snapshot.value.stale || Date.now() - snapshot.value.time >= refreshInterval) void refresh();
}

function scheduleRefresh() {
  clearInterval(timer);
  if (!isDesktop || !active || document.hidden) return;
  refreshIfStale();
  if (autoRefresh.value) timer = setInterval(refresh, refreshInterval);
}

watch(autoRefresh, () => {
  if (autoRefresh.value) scheduleRefresh();
  else clearInterval(timer);
});
onActivated(() => {
  active = true;
  scheduleRefresh();
  document.addEventListener("visibilitychange", scheduleRefresh);
});
onDeactivated(() => {
  active = false;
  clearInterval(timer);
  document.removeEventListener("visibilitychange", scheduleRefresh);
});
</script>

<template>
  <section class="page ports-page">
    <div class="ports-heading">
      <div>
        <h1>端口监测</h1>
        <p class="muted">查看本机监听端口，管理测试程序和已标记的服务。</p>
      </div>
      <BaseButton :loading="loading" :disabled="!isDesktop || busy" @click="refresh">刷新端口</BaseButton>
    </div>

    <div v-if="!isDesktop" class="notice">请在 Windows 桌面应用中使用端口监测，浏览器无法读取本机进程。</div>
    <div class="ports-summary">
      <span
        ><strong>{{ visible.length + visibleRuns.reduce((n, run) => n + runRows(run).length, 0) }}</strong> 个进程</span
      >
      <span
        ><strong>{{
          endpointCount + visibleRuns.flatMap(runRows).reduce((n, row) => n + shownEndpoints(row).length, 0)
        }}</strong>
        个监听 / 绑定地址</span
      >
      <span class="muted">{{ updatedAt ? `最近扫描 ${updatedAt}` : "尚未扫描" }}</span>
      <label><input v-model="autoRefresh" type="checkbox" :disabled="!isDesktop" /> 每 10 秒自动刷新</label>
    </div>

    <fieldset class="ports-scope" :disabled="stopping || tagging">
      <legend>监测范围</legend>
      <label v-for="item in scopes" :key="item.id">
        <input v-model="scope" type="radio" name="port-scope" :value="item.id" /> {{ item.label }}
      </label>
    </fieldset>
    <search class="ports-filters" aria-label="筛选端口">
      <input
        v-model="query"
        class="search"
        type="search"
        aria-label="搜索端口、PID、项目或进程"
        placeholder="搜索端口（如 8080）、PID、项目或进程…"
      />
      <select v-model="protocol" aria-label="协议">
        <option value="all">TCP + UDP</option>
        <option value="TCP">TCP</option>
        <option value="UDP">UDP</option>
      </select>
    </search>

    <div v-if="scope === 'managed' && visibleRuns.length" class="test-runs">
      <h2>运行中的测试服务</h2>
      <article v-for="run in visibleRuns" :key="run.id" class="process-card">
        <div class="process-heading">
          <strong>{{ run.name }}</strong>
          <BaseButton class="stop-button" size="sm" variant="danger" :disabled="busy" @click="stopRun(run)"
            >停止服务</BaseButton
          >
        </div>
        <div class="path">{{ run.project }}</div>
        <div class="endpoints">
          <code v-for="row in runRows(run)" :key="identity(row)">
            {{
              shownEndpoints(row)
                .map((e) => e.protocol + " " + e.port)
                .join(" · ")
            }}
          </code>
          <span v-if="!runRows(run).length" class="muted">尚未检测到监听端口</span>
        </div>
      </article>
    </div>
    <div v-if="visible.length" class="selection-bar">
      <label
        ><input
          type="checkbox"
          :checked="allVisibleSelected"
          :disabled="!selectableRows.length || busy"
          @change="selectVisible"
        />
        选择当前列表</label
      >
      <span>已选 {{ selectedRows.length }} 个进程</span>
      <BaseButton v-if="tagScope" :disabled="!tagSelection.length || busy" @click="tag(tagSelection)">
        {{ scope === "mine" ? "移出所选服务" : "将所选加入我的服务" }}
      </BaseButton>
      <BaseButton
        variant="danger"
        :disabled="!stoppableSelection.length || stoppableSelection.length > 64 || busy"
        :loading="stopping"
        @click="stop(stoppableSelection)"
        >停止所选进程<span v-if="stoppableSelection.length !== selectedRows.length"
          >（{{ stoppableSelection.length }}）</span
        ></BaseButton
      >
      <BaseButton v-if="selected.length" variant="ghost" :disabled="busy" @click="selected = []">清空选择</BaseButton>
    </div>
    <p v-if="visible.length" class="muted guidance">
      停止会立即结束整个进程并释放它的全部端口。可勾选前后端一起停止，每次最多 64 个；自动重启的服务会再次出现。
    </p>

    <div v-if="error" class="notice error" role="alert">
      {{ error }}<span v-if="updatedAt">（下方保留上次扫描结果）</span>
    </div>
    <div v-if="results.length" class="stop-results" role="status">
      <div v-for="result in results" :key="result.pid" :class="result.stopped ? 'success' : 'failure'">
        PID {{ result.pid }} · {{ result.message }}
      </div>
    </div>
    <div v-if="!visible.length && !visibleRuns.length && !error" class="empty">
      {{
        loading
          ? "正在读取本机端口和进程…"
          : !updatedAt
            ? "扫描结果将在这里显示"
            : scope === "managed" && !runs.length && !processes.length
              ? "当前没有运行中的测试服务。Agent 通过 myAPP 启动后会出现在这里。"
              : scope === "mine" && !query && protocol === "all"
                ? "当前没有正在监听端口的已标记服务。可在「疑似开发服务」或「全部进程」中加入。"
                : "没有符合条件的端口"
      }}
    </div>

    <article v-for="row in visible" :key="identity(row)" class="process-card">
      <div class="process-heading">
        <input
          v-model="selected"
          type="checkbox"
          :value="identity(row)"
          :aria-label="`选择 ${row.name}，PID ${row.pid}`"
          :disabled="!selectable(row) || busy"
        />
        <strong>{{ row.test_name || row.name }}</strong>
        <span v-if="row.test_name" class="muted">{{ row.name }}</span>
        <span class="muted">PID {{ row.pid }}</span>
        <span v-if="row.development && !row.test_name" class="tag">疑似开发服务</span>
        <BaseButton
          v-if="tagScope"
          class="tag-action"
          size="sm"
          :disabled="!row.service_key || busy"
          :title="row.service_key ? undefined : '无法读取稳定的应用标识'"
          @click="tag([row])"
        >
          {{ scope === "mine" ? "移出我的服务" : "加入我的服务" }}
        </BaseButton>
        <BaseButton
          :class="{ 'stop-button': !tagScope }"
          variant="danger"
          size="sm"
          :disabled="!!row.protected_reason || busy"
          :title="row.protected_reason ? protectedLabel(row) : '立即结束该进程并释放全部端口'"
          @click="stop([row])"
          >停止进程</BaseButton
        >
      </div>
      <div class="endpoints">
        <code v-for="endpoint in shownEndpoints(row)" :key="`${endpoint.protocol}:${endpoint.address}:${endpoint.port}`"
          >{{ endpoint.protocol }}
          {{ endpoint.address.includes(":") ? `[${endpoint.address}]` : endpoint.address }}:<b>{{
            endpoint.port
          }}</b></code
        >
      </div>
      <div class="path">
        <span class="muted">项目目录</span> {{ row.project_path || "未识别，可查看程序路径和启动命令" }}
      </div>
      <div class="path"><span class="muted">程序路径</span> {{ row.executable || "无权限读取或进程已退出" }}</div>
      <div v-if="row.protected_reason" class="muted protection">{{ protectedLabel(row) }}</div>
      <details>
        <summary>启动命令与进程信息</summary>
        <p class="muted">父进程 PID {{ row.parent_pid }} · 启动标识 {{ row.started_at || "不可用" }}</p>
        <pre>{{ row.command_line || "无权限读取或进程未提供命令行" }}</pre>
      </details>
    </article>
  </section>
</template>

<style scoped>
.ports-page {
  max-width: 1200px;
}
.ports-heading,
.ports-summary,
.ports-filters,
.selection-bar,
.process-heading {
  display: flex;
  align-items: center;
  gap: 12px;
  flex-wrap: wrap;
}
.ports-heading {
  justify-content: space-between;
}
h1 {
  margin: 0;
}
.ports-heading > div:first-child {
  margin-right: auto;
}
.ports-scope {
  display: flex;
  flex-wrap: wrap;
  gap: 16px;
  border: 0;
  padding: 0;
  margin: 0 0 16px;
}
.ports-scope legend {
  font-weight: 600;
  margin-bottom: 6px;
}
.ports-heading p {
  margin: 8px 0 0;
}
.ports-summary {
  margin: 22px 0 16px;
  padding: 14px;
  background: var(--bg-panel);
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
}
.ports-summary strong {
  color: var(--text-strong);
  font-size: 20px;
}
.ports-summary label {
  margin-left: auto;
}
label {
  display: inline-flex;
  align-items: center;
  gap: 6px;
}
.search,
select {
  border: 1px solid var(--border-strong);
  border-radius: var(--radius-sm);
  padding: 8px 10px;
  font: inherit;
  color: var(--text);
  background: var(--bg-app);
}
.search {
  flex: 1;
  min-width: 220px;
}
.search:focus,
select:focus {
  outline: 2px solid var(--focus-ring);
}
.guidance {
  font-size: 12px;
  line-height: 1.7;
}
.selection-bar {
  margin-top: 20px;
  font-size: 13px;
}
.process-card {
  content-visibility: auto;
  contain-intrinsic-size: auto 180px;
  border: 1px solid var(--border);
  border-radius: var(--radius-lg);
  padding: 16px;
  margin-top: 12px;
  background: var(--bg-app);
}
.process-heading strong {
  color: var(--text-strong);
}
.tag-action,
.stop-button {
  margin-left: auto;
}
.tag {
  background: var(--primary-soft);
  color: var(--primary-soft-text);
  padding: 3px 7px;
  border-radius: var(--radius-sm);
  font-size: 11px;
}
.endpoints {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin: 14px 0;
}
.endpoints code {
  background: var(--bg-sunken);
  border: 1px solid var(--border-faint);
  padding: 4px 8px;
  border-radius: var(--radius-sm);
  overflow-wrap: anywhere;
}
.endpoints b {
  color: var(--primary);
}
.path {
  overflow-wrap: anywhere;
  font-size: 12px;
  line-height: 1.8;
}
.path span {
  margin-right: 8px;
}
.protection {
  font-size: 12px;
  margin-top: 6px;
}
details {
  margin-top: 12px;
  font-size: 12px;
}
summary {
  cursor: pointer;
  color: var(--text-muted);
}
pre {
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  background: var(--bg-sunken);
  padding: 10px;
  border-radius: var(--radius-sm);
  user-select: text;
}
.notice,
.stop-results {
  padding: 12px;
  margin-top: 14px;
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
}
.notice {
  background: var(--info-bg);
  color: var(--info-text);
}
.error {
  color: var(--err-text);
  background: var(--err-bg);
  border-color: var(--err-border);
}
.success {
  color: var(--ok-text);
}
.failure {
  color: var(--err-text);
}
.empty {
  padding: 40px;
  text-align: center;
  color: var(--text-muted);
}
input[type="checkbox"] {
  accent-color: var(--primary);
}
</style>
