import { reactive, readonly } from "vue";

export type LeaveReason = "quit" | "update";
type WorkGuard = () => string | null;
const guards = new Set<WorkGuard>();
const state = reactive({ open: false, reason: "quit" as LeaveReason, messages: [] as string[] });
export const leaveDialog = readonly(state);
let pending: Promise<boolean> | null = null;
let settle: ((allowed: boolean) => void) | null = null;

/** Editors and job queues register a live check and unregister on disposal. */
export function registerWorkGuard(check: WorkGuard): () => void {
  guards.add(check);
  return () => guards.delete(check);
}

export function requestLeavePermission(reason: LeaveReason): Promise<boolean> {
  if (pending) return state.reason === reason ? pending : Promise.resolve(false);
  const messages: string[] = [];
  for (const check of guards) {
    try {
      const message = check();
      if (message) messages.push(message);
    } catch {
      return Promise.reject(new Error("无法确认当前工作状态，请稍后重试。"));
    }
  }
  if (!messages.length) return Promise.resolve(true);
  state.reason = reason;
  state.messages = messages;
  state.open = true;
  pending = new Promise((resolve) => {
    settle = resolve;
  });
  return pending;
}

export function resolveLeavePermission(allowed: boolean) {
  const resolve = settle;
  state.open = false;
  state.messages = [];
  settle = null;
  pending = null;
  resolve?.(allowed);
}
