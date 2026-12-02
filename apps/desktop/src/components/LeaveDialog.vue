<script setup lang="ts">
import { ref, watch, nextTick, onUnmounted } from "vue";
import { choosingCloseAction, finishCloseChoice } from "@/lib/startup";
import { leaveDialog, resolveLeavePermission } from "@/lib/workGuard";

const closeDialog = ref<HTMLDialogElement | null>(null);
const rememberChoice = ref(false);
watch(
  [choosingCloseAction, closeDialog],
  ([open]) => {
    if (open) {
      rememberChoice.value = false;
      closeDialog.value?.showModal();
    } else closeDialog.value?.close();
  },
  { flush: "post", immediate: true },
);

function onCloseChoice(event: Event) {
  const dialog = event.currentTarget as HTMLDialogElement;
  const action = dialog.returnValue;
  dialog.returnValue = "";
  finishCloseChoice(action === "hide" || action === "quit" ? action : "cancel", rememberChoice.value);
}

const dialog = ref<HTMLDialogElement | null>(null);
watch(
  () => leaveDialog.open,
  async (open) => {
    await nextTick();
    if (open) dialog.value?.showModal();
    else dialog.value?.close();
  },
  { immediate: true },
);
onUnmounted(() => {
  finishCloseChoice("cancel");
  resolveLeavePermission(false);
});
</script>

<template>
  <dialog
    ref="closeDialog"
    class="leave-dialog"
    aria-labelledby="close-title"
    aria-describedby="close-description"
    @close="onCloseChoice"
  >
    <h2 id="close-title">关闭主窗口</h2>
    <p id="close-description">最小化到托盘后，应用会继续在后台运行。单击托盘图标可恢复主窗口。</p>
    <label class="remember-choice"
      ><input v-model="rememberChoice" type="checkbox" />记住我的选择（可在设置中修改）</label
    >
    <form method="dialog" class="leave-actions">
      <button class="update-btn" value="cancel">取消</button>
      <button class="update-btn" value="quit">退出应用</button>
      <button class="update-btn primary" value="hide" autofocus>最小化到托盘</button>
    </form>
  </dialog>
  <dialog
    ref="dialog"
    class="leave-dialog"
    aria-labelledby="leave-title"
    @cancel.prevent="resolveLeavePermission(false)"
  >
    <h2 id="leave-title">{{ leaveDialog.reason === "update" ? "安装更新前确认" : "退出前确认" }}</h2>
    <ul>
      <li v-for="(message, index) in leaveDialog.messages" :key="index">{{ message }}</li>
    </ul>
    <p>继续将中断当前工作，未保存的更改可能丢失。</p>
    <div class="leave-actions">
      <button class="update-btn" autofocus @click="resolveLeavePermission(false)">继续工作</button>
      <button class="update-btn primary" @click="resolveLeavePermission(true)">
        {{ leaveDialog.reason === "update" ? "继续安装" : "仍然退出" }}
      </button>
    </div>
  </dialog>
</template>

<style scoped>
.leave-dialog {
  color: var(--text);
  background: var(--bg-app);
  border: 1px solid var(--border);
  border-radius: 16px;
  padding: 28px;
  width: min(440px, 90vw);
}
.leave-dialog::backdrop {
  background: var(--dialog-backdrop);
  overflow: hidden;
  overscroll-behavior: contain;
}
.leave-dialog:modal {
  overscroll-behavior: contain;
}
.remember-choice {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  min-height: 44px;
  cursor: pointer;
}
.remember-choice input {
  accent-color: var(--primary);
}
.leave-dialog h2 {
  color: var(--text-strong);
  font-size: 20px;
  margin-top: 0;
}
.leave-dialog p,
.leave-dialog li {
  line-height: 1.8;
}
.leave-actions {
  display: flex;
  flex-wrap: wrap;
  justify-content: flex-end;
  gap: 12px;
  margin-top: 24px;
}
</style>
