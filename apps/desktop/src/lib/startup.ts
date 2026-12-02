import { listen } from "@tauri-apps/api/event";
import { ref } from "vue";
import { backend } from "./backend";
import { requestLeavePermission } from "./workGuard";
import { toastError } from "./toast";

export const APP_CLOSE_REQUESTED_EVENT = "myapp-app-close-requested";
export const APP_OPEN_FILES_EVENT = "myapp-open-files";
export const APP_OPEN_DEEP_LINKS_EVENT = "myapp-open-deep-links";

let frontendReady = false;
type CloseAction = "hide" | "quit" | "cancel";
export type ClosePreference = "ask" | "hide" | "quit";
export const closePreference = ref<ClosePreference>("ask");
let preferenceLoaded = false;
let preferenceTask: Promise<void> = Promise.resolve();

export function loadClosePreference() {
  preferenceTask = preferenceTask
    .catch(() => {})
    .then(async () => {
      if (preferenceLoaded) return;
      const settings = await backend.loadDesktopSettings();
      closePreference.value = settings.closeActionPrompted ? (settings.quitOnClose ? "quit" : "hide") : "ask";
      preferenceLoaded = true;
    });
  return preferenceTask;
}

export function saveClosePreference(value: ClosePreference) {
  preferenceTask = preferenceTask
    .catch(() => {})
    .then(async () => {
      const settings = await backend.loadDesktopSettings();
      await backend.saveDesktopSettings({
        ...settings,
        closeActionPrompted: value !== "ask",
        quitOnClose: value === "quit",
      });
      closePreference.value = value;
      preferenceLoaded = true;
    });
  return preferenceTask;
}

type CloseChoice = { action: CloseAction; remember: boolean };
export const choosingCloseAction = ref(false);
let resolveChoice: ((choice: CloseChoice) => void) | undefined;

function chooseCloseAction(): Promise<CloseChoice> {
  return new Promise((resolve) => {
    resolveChoice = resolve;
    choosingCloseAction.value = true;
  });
}

export function finishCloseChoice(action: CloseAction, remember = false) {
  choosingCloseAction.value = false;
  resolveChoice?.({ action, remember });
  resolveChoice = undefined;
}

export async function markFrontendReady(): Promise<void> {
  await backend.markFrontendReady();
  frontendReady = true;
}

/** Subscribe before mounting; roll back a partial subscription on failure. */
export async function connectStartupEvents(): Promise<() => void> {
  const cleanup: Array<() => void> = [];
  const disconnect = () => {
    cleanup.splice(0).forEach((unlisten) => unlisten());
    finishCloseChoice("cancel");
    frontendReady = false;
  };
  let closing = false;
  async function requestClose(target: string) {
    if (closing) return;
    closing = true;
    try {
      let choice: CloseChoice = { action: "quit", remember: false };
      if (target !== "quit") {
        const preference = await loadClosePreference().then(
          () => closePreference.value,
          () => "ask" as const,
        );
        choice = preference === "ask" ? await chooseCloseAction() : { action: preference, remember: false };
      }
      if (choice.action === "cancel") return;
      if (choice.action === "quit" && !(await requestLeavePermission("quit"))) return;
      if (choice.remember) await saveClosePreference(choice.action);
      await backend.completeAppClose(choice.action);
    } catch (error) {
      toastError(String(error));
    } finally {
      closing = false;
    }
  }
  try {
    cleanup.push(
      await listen<string>(APP_CLOSE_REQUESTED_EVENT, (event) => requestClose(event.payload), { target: "main" }),
    );
    // Business modules may subscribe separately. Never log user paths or
    // deep-link query parameters: they can contain credentials.
    cleanup.push(await onAppOpenFiles(() => {}));
    cleanup.push(await onAppOpenDeepLinks(() => {}));
    return disconnect;
  } catch (error) {
    disconnect();
    throw error;
  }
}

export function isFrontendReady(): boolean {
  return frontendReady;
}

/** 订阅二次启动带入的文件路径。 */
export function onAppOpenFiles(handler: (paths: string[]) => void): Promise<() => void> {
  return listen<string[]>(APP_OPEN_FILES_EVENT, (event) => handler(event.payload));
}

/** 订阅二次启动带入的深链接。 */
export function onAppOpenDeepLinks(handler: (links: string[]) => void): Promise<() => void> {
  return listen<string[]>(APP_OPEN_DEEP_LINKS_EVENT, (event) => handler(event.payload));
}
