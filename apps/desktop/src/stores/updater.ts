import { computed, ref } from "vue";
import { defineStore } from "pinia";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { backend, UPDATE_DOWNLOAD_PROGRESS_EVENT } from "@/lib/backend";
import type { DownloadedUpdate, UpdateDownloadProgress, UpdateInfo } from "@/lib/backend";
import { useAppStore } from "./app";
import { requestLeavePermission } from "@/lib/workGuard";
import { APP_NAME, UPDATES_ENABLED } from "@/lib/identity";

export type UpdateState = "idle" | "checking" | "available" | "downloading" | "downloaded" | "none";

// 启动后延迟自动检查，避免与首帧渲染争抢资源
const AUTO_CHECK_DELAY_MS = 3000;
const CHECK_INTERVAL_MS = 30 * 60 * 1000;
const RETRY_INTERVAL_MS = 5 * 60 * 1000;

const isTauri = typeof window.__TAURI_INTERNALS__ !== "undefined";

/**
 * 自动更新状态机：定时检查 → 后台下载 → 等待用户点击 → 重启安装。
 * 生命周期由 App.vue 驱动（start/stop），标题栏与设置页都能读写同一份状态。
 */
export const useUpdaterStore = defineStore("updater", () => {
  const app = useAppStore();

  const info = ref<UpdateInfo | null>(null);
  const cached = ref<DownloadedUpdate | null>(null);
  const state = ref<UpdateState>("idle");
  const error = ref("");
  const progress = ref<{ downloaded: number; total: number | null } | null>(null);
  const installing = ref(false);
  const initializing = ref(false);
  // 手动检查的结果反馈（已是最新 / 检查失败），避免“点了没反应”
  const notice = ref<{ kind: "info" | "error"; text: string } | null>(null);

  let unlistenProgress: UnlistenFn | null = null;
  let autoCheckTimer: number | null = null;
  let noticeTimer: number | null = null;
  let started = false;
  let lifecycle = 0;
  let activeAttempt: { id: string; version: string } | null = null;

  const dismissed = ref(false);
  const bannerVisible = computed(
    () => !dismissed.value && ["available", "downloading", "downloaded"].includes(state.value),
  );
  const actionable = computed(
    () => state.value === "downloaded" || (state.value === "available" && !info.value?.manual_update_only),
  );
  const progressPercent = computed(() => {
    const current = progress.value;
    if (!current || !current.total) return null;
    return Math.min(100, Math.round((current.downloaded / current.total) * 100));
  });

  function showNotice(kind: "info" | "error", text: string) {
    notice.value = { kind, text };
    if (noticeTimer !== null) window.clearTimeout(noticeTimer);
    noticeTimer = window.setTimeout(
      () => {
        notice.value = null;
        noticeTimer = null;
      },
      kind === "error" ? 8000 : 3500,
    );
  }

  function dismissNotice() {
    notice.value = null;
    if (noticeTimer !== null) {
      window.clearTimeout(noticeTimer);
      noticeTimer = null;
    }
  }

  function attemptId(): string {
    if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
      return crypto.randomUUID();
    }
    return `attempt-${Date.now()}-${Math.random().toString(16).slice(2)}`;
  }

  async function check(manual = false) {
    if (!UPDATES_ENABLED) {
      if (manual) showNotice("info", "更新服务尚未配置，当前版本可正常使用。");
      return;
    }
    if (initializing.value || installing.value || state.value === "checking" || state.value === "downloading") return;
    if (cached.value) {
      state.value = "downloaded";
      if (manual) {
        showNotice("info", `版本 ${cached.value.version} 已下载，可点击更新按钮继续安装。`);
      }
      return;
    }
    const generation = lifecycle;
    state.value = "checking";
    error.value = "";
    if (manual) dismissNotice();
    try {
      const result = await backend.checkForUpdates();
      if (generation !== lifecycle) return;
      info.value = result;
      state.value = result.update_available ? "available" : "none";
      if (result.update_available && !result.manual_update_only) await download();
      // 自动检查时静默，只有用户主动点“检查更新”才提示“已是最新”
      if (!result.update_available && manual) {
        showNotice("info", `已是最新版本（v${result.current_version}）`);
      }
    } catch (err) {
      if (generation !== lifecycle) return;
      console.error("[UPDATE] check failed", err);
      error.value = String(err);
      state.value = "idle";
      if (manual) showNotice("error", `检查更新失败：${String(err)}`);
    } finally {
      if (manual && error.value) scheduleCheck(RETRY_INTERVAL_MS, generation);
    }
  }

  // 启动时先看缓存里是否已有校验通过的更新包，避免重复下载。
  async function restore(generation = lifecycle): Promise<boolean> {
    try {
      const found = await backend.getDownloadedUpdate();
      if (generation !== lifecycle) return false;
      cached.value = found;
      if (!found) return false;
      info.value = {
        current_version: app.version,
        latest_version: found.version,
        update_available: true,
        portable_mode: found.portable_mode,
        manual_update_only: false,
        release_name: `${APP_NAME} v${found.version}`,
        release_url: found.release_url,
        release_notes: found.release_notes,
      };
      state.value = "downloaded";
      return true;
    } catch (err) {
      console.error("[UPDATE] restore cached update failed", err);
      return false;
    }
  }

  async function install() {
    const target = cached.value;
    if (!UPDATES_ENABLED || !target || installing.value || initializing.value) return;
    const generation = lifecycle;
    installing.value = true;
    error.value = "";
    try {
      // 安装成功会重启应用，这里的 Promise 通常不会 resolve。
      if (!(await requestLeavePermission("update")) || generation !== lifecycle) return;
      await backend.installDownloadedUpdate(target.cache_id, target.version);
    } catch (err) {
      if (generation !== lifecycle) return;
      console.error("[UPDATE] install failed", err);
      error.value = String(err);
      // A failed revalidation can evict the backend cache. Reconcile before
      // offering retry so the UI cannot stay stuck on a nonexistent package.
      const restored = await restore(generation);
      if (generation !== lifecycle) return;
      if (!restored) {
        cached.value = null;
        state.value = info.value?.update_available ? "available" : "idle";
      }
    } finally {
      if (generation === lifecycle) installing.value = false;
    }
  }

  async function download() {
    if (!UPDATES_ENABLED || initializing.value || installing.value || state.value !== "available") return;
    if (cached.value) {
      state.value = "downloaded";
      return;
    }
    const target = info.value;
    if (!target || target.manual_update_only) return;
    const generation = lifecycle;
    state.value = "downloading";
    error.value = "";
    progress.value = { downloaded: 0, total: null };
    activeAttempt = { id: attemptId(), version: target.latest_version.replace(/^v/, "") };
    try {
      const downloaded = await backend.downloadUpdate(
        target.latest_version,
        activeAttempt.id,
        target.release_notes || "",
      );
      if (generation !== lifecycle) return;
      cached.value = downloaded;
      state.value = "downloaded";
    } catch (err) {
      if (generation !== lifecycle) return;
      console.error("[UPDATE] download failed", err);
      error.value = String(err);
      state.value = "available";
    } finally {
      if (generation === lifecycle) activeAttempt = null;
    }
  }

  async function onClick() {
    dismissed.value = false;
    if (initializing.value || installing.value || state.value === "checking" || state.value === "downloading") return;
    if (state.value === "available") {
      const generation = lifecycle;
      await download();
      if (error.value) scheduleCheck(RETRY_INTERVAL_MS, generation);
      return;
    }
    if (state.value === "downloaded") {
      await install();
      return;
    }
    await check(true);
  }

  function title(): string {
    if (!UPDATES_ENABLED) return "更新服务待配置";
    if (installing.value) return "正在准备重启更新…";
    switch (state.value) {
      case "checking":
        return "正在检查更新…";
      case "available":
        return info.value?.manual_update_only ? "此版本需要手动安装更新" : "下载更新失败，点击重试";
      case "downloading":
        return progressPercent.value === null ? "正在下载更新…" : `正在下载更新 ${progressPercent.value}%`;
      case "downloaded":
        return `版本 ${cached.value?.version ?? ""} 已就绪，点击重启更新`;
      case "none":
        return "已是最新版本";
      default:
        return "检查更新";
    }
  }

  // Recursive timeout starts the next interval only after the current attempt completes.
  function scheduleCheck(delay: number, generation = lifecycle) {
    if (!started || generation !== lifecycle) return;
    if (autoCheckTimer !== null) window.clearTimeout(autoCheckTimer);
    autoCheckTimer = window.setTimeout(async () => {
      autoCheckTimer = null;
      try {
        await check();
      } finally {
        scheduleCheck(error.value ? RETRY_INTERVAL_MS : CHECK_INTERVAL_MS, generation);
      }
    }, delay);
  }

  /** 挂载时调用：订阅下载进度、恢复缓存更新、安排自动检查。 */
  async function start() {
    if (started || !isTauri || !UPDATES_ENABLED) return;
    started = true;
    initializing.value = true;
    const generation = ++lifecycle;
    try {
      await app.init();
      if (generation !== lifecycle) return;
      const unlisten = await listen<UpdateDownloadProgress>(UPDATE_DOWNLOAD_PROGRESS_EVENT, (event) => {
        if (
          generation !== lifecycle ||
          !activeAttempt ||
          event.payload.attempt_id !== activeAttempt.id ||
          event.payload.version !== activeAttempt.version
        )
          return;
        progress.value = { downloaded: event.payload.downloaded, total: event.payload.total };
      });
      if (generation !== lifecycle) {
        unlisten();
        return;
      }
      unlistenProgress = unlisten;
      await restore(generation);
      if (generation !== lifecycle) return;
      scheduleCheck(cached.value ? CHECK_INTERVAL_MS : AUTO_CHECK_DELAY_MS, generation);
    } catch (err) {
      if (generation === lifecycle) {
        stop();
        error.value = String(err);
      }
    } finally {
      if (generation === lifecycle) initializing.value = false;
    }
  }

  /** 卸载时调用：释放事件订阅与定时器。 */
  function stop() {
    lifecycle += 1;
    if (state.value === "downloading") void backend.cancelUpdateDownload().catch(console.error);
    if (state.value === "checking" || state.value === "downloading") state.value = "idle";
    activeAttempt = null;
    installing.value = false;
    initializing.value = false;
    unlistenProgress?.();
    unlistenProgress = null;
    if (autoCheckTimer !== null) {
      window.clearTimeout(autoCheckTimer);
      autoCheckTimer = null;
    }
    if (noticeTimer !== null) {
      window.clearTimeout(noticeTimer);
      noticeTimer = null;
    }
    started = false;
  }

  return {
    info,
    cached,
    state,
    error,
    progress,
    installing,
    initializing,
    notice,
    bannerVisible,
    actionable,
    dismiss: () => {
      dismissed.value = true;
    },
    progressPercent,
    check,
    install,
    download,
    onClick,
    dismissNotice,
    title,
    start,
    stop,
  };
});
