<script setup lang="ts">
// MCP 代理（Codex 接入）管理面板。
// 展示网关状态、外部 MCP 服务器列表与生命周期状态（active/failed/circuitOpen/killed）、
// 工具缓存，支持刷新工具列表、重载配置、启停单个后端。
import { computed, onMounted, ref } from "vue";
import { backend } from "../lib/backend";

interface McpServer {
  name: string;
  enabled: boolean;
  transport: string;
  toolPrefix: string;
  command: string | null;
  url: string | null;
  cachedTools: number;
  status: string;
  consecutiveFailures: number;
  lastError: string | null;
  autoStart: boolean;
}

interface McpStatus {
  port: number;
  servers: McpServer[];
  refreshedAt: string;
  metaMode: boolean;
  autoWarmStart: boolean;
}

interface RefreshReport {
  server: string;
  ok: boolean;
  skipped: boolean;
  toolCount: number;
  error: string | null;
}

const emit = defineEmits<{ (e: "configure"): void }>();

const status = ref<McpStatus | null>(null);
const error = ref("");
const busy = ref(false);
const lastReport = ref<RefreshReport[] | null>(null);

const selectionKey = "mcp.batchStartServers";
const checked = ref<string[]>([]);
const launchResults = ref<Record<string, string>>({});
const selectedServers = computed(
  () => status.value?.servers.filter((server) => canStart(server) && checked.value.includes(server.name)) ?? [],
);

function canStart(server: McpServer) {
  return server.enabled && server.autoStart && server.status !== "killed";
}

function toggleServer(name: string, include: boolean) {
  checked.value = checked.value.filter((item) => item !== name);
  if (include) checked.value.push(name);
  try {
    localStorage.setItem(selectionKey, JSON.stringify(checked.value));
  } catch {
    error.value = "无法保存勾选，下次打开时需要重新选择。";
  }
}

async function startServers(servers: McpServer[]) {
  if (busy.value || !servers.length) return;
  busy.value = true;
  error.value = "";
  launchResults.value = {};
  try {
    for (const server of servers) {
      launchResults.value[server.name] = "正在启动…";
      try {
        await backend.mcpStartServerApp(server.name);
        launchResults.value[server.name] = "应用已就绪";
      } catch (cause) {
        launchResults.value[server.name] = String(cause);
      }
    }
  } finally {
    busy.value = false;
  }
}

const statusLabel: Record<string, string> = {
  unknown: "未探测",
  active: "正常",
  failed: "故障",
  circuitOpen: "熔断",
  killed: "已停用",
};

const statusClass: Record<string, string> = {
  unknown: "off",
  active: "ok",
  failed: "err",
  circuitOpen: "warn",
  killed: "off",
};

function fmtTs(ts: string | null | undefined): string {
  if (!ts) return "未刷新";
  // unix seconds (gateway stores seconds since epoch)
  const n = Number(ts);
  if (!Number.isFinite(n) || n <= 0) return ts;
  const d = new Date(n * 1000);
  const p = (x: number) => String(x).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`;
}

async function load() {
  try {
    status.value = await backend.mcpStatus();
    error.value = "";
  } catch (e) {
    error.value = String(e);
  }
}

async function refreshTools() {
  busy.value = true;
  lastReport.value = null;
  try {
    const r = await backend.mcpRefreshTools();
    lastReport.value = r.refreshed ?? [];
    await load();
  } catch (e) {
    error.value = String(e);
  } finally {
    busy.value = false;
  }
}

async function reloadConfig() {
  busy.value = true;
  try {
    await backend.mcpReloadConfig();
    await load();
  } catch (e) {
    error.value = String(e);
  } finally {
    busy.value = false;
  }
}

async function killServer(name: string) {
  busy.value = true;
  try {
    await backend.mcpKillServer(name);
    await load();
  } catch (e) {
    error.value = String(e);
  } finally {
    busy.value = false;
  }
}

async function reviveServer(name: string) {
  busy.value = true;
  try {
    await backend.mcpReviveServer(name);
    await load();
  } catch (e) {
    error.value = String(e);
  } finally {
    busy.value = false;
  }
}

onMounted(() => {
  try {
    const saved = JSON.parse(localStorage.getItem(selectionKey) ?? "[]");
    if (Array.isArray(saved)) checked.value = saved.filter((name) => typeof name === "string");
  } catch {
    checked.value = [];
  }
  void load();
});
</script>

<template>
  <section class="card mcp-card">
    <div class="mcp-head">
      <div>
        <h1>MCP 代理</h1>
        <p class="muted" style="margin: 2px 0 0">勾选常用服务器，即可一键启动对应应用。</p>
      </div>
      <div class="mcp-actions">
        <button class="tb-btn" @click="emit('configure')">配置服务器</button>
        <button class="tb-btn" :disabled="busy" @click="reloadConfig">重载配置</button>
        <button class="tb-btn" :disabled="busy" @click="refreshTools">刷新工具列表</button>
        <button
          class="tb-btn primary"
          :disabled="busy || !selectedServers.length"
          @click="startServers(selectedServers)"
        >
          一键启动<span v-if="selectedServers.length">（{{ selectedServers.length }}）</span>
        </button>
      </div>
    </div>

    <p v-if="error" class="mcp-error">{{ error }}</p>

    <template v-if="status">
      <div class="mcp-statusline">
        <span class="badge ok">网关在线</span>
        <span class="muted"
          >端口 <code>{{ status.port }}</code></span
        >
        <span class="muted"
          >缓存刷新 <code>{{ fmtTs(status.refreshedAt) }}</code></span
        >
        <span class="muted"
          >服务器 <code>{{ status.servers.length }}</code> 个 · 工具缓存
          <code>{{ status.servers.reduce((n, s) => n + s.cachedTools, 0) }}</code> 个</span
        >
        <span
          class="muted"
          title="meta 模式：只暴露 gateway_search/gateway_invoke 等少量元工具，防止大量工具撑爆上下文"
        >
          模式 <code>{{ status.metaMode ? "meta（按需搜索调用）" : "全量暴露" }}</code>
        </span>
        <span v-if="status.autoWarmStart" class="muted" title="启动时自动连接外部 MCP 预取工具缓存，失败自动重试">
          <span class="badge ok">自动预取已开</span>
        </span>
      </div>

      <div v-if="status.servers.length === 0" class="mcp-empty">
        <p>尚未配置任何外部 MCP 服务器。</p>
        <p class="muted">
          点上方「配置服务器」在界面里新增（支持 stdio / http、环境变量、按需自动启动等），
          保存后网关立即加载；自动预取会在启动时扫描工具（也可手动点「刷新工具列表」）。
        </p>
      </div>

      <div v-else class="mcp-servers">
        <ul aria-label="MCP 服务器列表" class="server-list">
          <li v-for="s in status.servers" :key="s.name" class="server-item">
            <div class="server-summary">
              <label class="server-name">
                <input
                  type="checkbox"
                  :aria-label="`一键启动包含 ${s.name}`"
                  :checked="canStart(s) && checked.includes(s.name)"
                  :disabled="busy || !canStart(s)"
                  @change="toggleServer(s.name, ($event.target as HTMLInputElement).checked)"
                />
                <strong>{{ s.name }}</strong>
              </label>
              <div class="server-meta">
                <span :class="['badge', statusClass[s.status] ?? 'off']" :title="s.lastError || ''">{{
                  statusLabel[s.status] ?? s.status
                }}</span>
                <span>{{ s.transport }} · {{ s.cachedTools }} 个工具</span>
                <span v-if="s.consecutiveFailures">连续失败 {{ s.consecutiveFailures }}</span>
              </div>
              <div class="server-actions">
                <button
                  class="tb-btn small-btn"
                  :disabled="busy || !canStart(s)"
                  :aria-label="`启动 ${s.name}`"
                  :title="s.autoStart ? '启动桌面应用' : '未配置桌面应用启动方式'"
                  @click="startServers([s])"
                >
                  启动
                </button>
                <button
                  v-if="s.status !== 'killed'"
                  class="tb-btn small-btn"
                  :disabled="busy"
                  @click="killServer(s.name)"
                >
                  停用
                </button>
                <button v-else class="tb-btn primary small-btn" :disabled="busy" @click="reviveServer(s.name)">
                  恢复
                </button>
              </div>
            </div>
            <details class="server-details">
              <summary>连接详情</summary>
              <dl>
                <dt>前缀</dt>
                <dd>
                  <code>{{ s.toolPrefix }}</code>
                </dd>
                <dt>目标</dt>
                <dd>
                  <code>{{ s.command || s.url || "—" }}</code>
                </dd>
                <template v-if="s.lastError"
                  ><dt>最近错误</dt>
                  <dd>{{ s.lastError }}</dd></template
                >
              </dl>
            </details>
            <div v-if="launchResults[s.name]" role="status">{{ launchResults[s.name] }}</div>
          </li>
        </ul>
        <p
          v-if="status.servers.some((s) => s.status === 'failed' || s.status === 'circuitOpen')"
          class="muted"
          style="font-size: 12px"
        >
          提示：故障/熔断的后端会保留工具缓存（Codex 仍可发现），外部 MCP
          恢复后调用自动成功；熔断会在重置时间后自动恢复，也可点「恢复」立即启用。
        </p>
      </div>

      <div v-if="lastReport && lastReport.length" class="mcp-report">
        <h4>刷新结果</h4>
        <ul>
          <li v-for="r in lastReport" :key="r.server">
            <span :class="['badge', r.skipped ? 'off' : r.ok ? 'ok' : 'err']">{{
              r.skipped ? "跳过" : r.ok ? "成功" : "失败"
            }}</span>
            <code>{{ r.server }}</code>
            <template v-if="r.ok">：缓存 {{ r.toolCount }} 个工具</template>
            <span v-else class="muted">：{{ r.error }}</span>
          </li>
        </ul>
      </div>

      <details class="mcp-hint">
        <summary>Codex 接入方式</summary>
        <p>写入 <code>~/.codex/config.toml</code></p>
        <pre>
[mcp_servers.myapp]
url = "http://127.0.0.1:{{ status.port }}/mcp"</pre>
        <p class="muted">
          或用 stdio 入口：<code>command = "…MyApp.exe"</code>、<code>args = ["--mcp-proxy"]</code
          >（代理会自动拉起本程序）
        </p>
        <p v-if="status.metaMode" class="muted" style="margin-top: 4px">
          meta 模式下客户端先调用 <code>gateway_search_tools(query)</code> 搜索工具，再用
          <code>gateway_invoke(server, tool, arguments)</code> 调用；详见《MCP代理-Codex接入指南.md》。
        </p>
      </details>
    </template>
  </section>
</template>

<style scoped>
.mcp-card {
  container-type: inline-size;
  overflow-wrap: anywhere;
}
.mcp-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}
.mcp-head h1 {
  margin: 0 0 4px;
}
.mcp-actions {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}
.mcp-error {
  color: var(--err-text);
  background: var(--err-bg);
  border: 1px solid var(--err-border);
  border-radius: 8px;
  padding: 8px 12px;
  font-size: 13px;
  margin: 10px 0 0;
}
.mcp-statusline {
  display: flex;
  align-items: center;
  gap: 14px;
  flex-wrap: wrap;
  margin: 12px 0;
  font-size: 13px;
}
.badge {
  display: inline-block;
  padding: 2px 8px;
  border-radius: 999px;
  font-size: 12px;
  font-weight: 600;
}
.badge.ok {
  background: var(--ok-soft-bg);
  color: var(--ok-soft-text);
}
.badge.off {
  background: var(--bg-hover);
  color: var(--text-muted);
}
.badge.err {
  background: var(--err-bg);
  color: var(--err-text);
}
.badge.warn {
  background: var(--warn-bg);
  color: var(--warn-text);
}
.mcp-empty {
  background: var(--bg-sunken);
  border: 1px dashed var(--border-strong);
  border-radius: 10px;
  padding: 14px 16px;
  font-size: 13px;
  margin: 8px 0;
}
.mcp-empty p {
  margin: 4px 0;
}
.mcp-servers .server-list {
  list-style: none;
  padding: 0;
  border-top: 1px solid var(--border);
}
.server-item {
  padding: 12px 0;
  border-bottom: 1px solid var(--border);
}
.server-summary {
  display: grid;
  grid-template-columns: minmax(0, 1fr) minmax(0, 1fr) auto;
  align-items: center;
  gap: 8px 16px;
}
.server-name,
.server-meta,
.server-actions {
  display: flex;
  align-items: center;
  gap: 8px;
}
.server-name {
  font-size: 15px;
}
.server-meta,
.server-actions {
  flex-wrap: wrap;
}
.server-meta,
.server-details {
  color: var(--text-muted);
}
.server-details {
  margin-top: 6px;
}
summary {
  cursor: pointer;
}
.server-details dl {
  display: grid;
  grid-template-columns: auto minmax(0, 1fr);
  gap: 4px 12px;
  margin: 8px 0;
}
.server-details dd {
  margin: 0;
  user-select: text;
}
@container (max-width: 48rem) {
  .server-summary {
    grid-template-columns: minmax(0, 1fr) auto;
  }
  .server-meta {
    grid-row: 2;
    grid-column: 1 / -1;
  }
  .server-actions {
    grid-area: 1 / 2;
  }
  .mcp-statusline {
    gap: 4px 12px;
  }
}
.small-btn {
  padding: 3px 10px;
  font-size: 12px;
}
.mcp-report {
  background: var(--bg-sunken);
  border-radius: 10px;
  padding: 10px 14px;
  font-size: 13px;
  margin: 8px 0;
}
.mcp-report h4,
.mcp-hint h4 {
  margin: 0 0 6px;
  font-size: 13px;
}
.mcp-report ul {
  margin: 0;
  padding-left: 18px;
}
.mcp-report li {
  margin: 3px 0;
}
.mcp-hint {
  margin-top: 12px;
  border-top: 1px solid var(--border);
  padding-top: 10px;
}
.mcp-hint pre {
  background: var(--bg-hover);
  border-radius: 8px;
  padding: 10px 12px;
  font-size: 12px;
  margin: 6px 0;
  overflow-x: auto;
}
</style>
