<script setup lang="ts">
import { invoke } from "@tauri-apps/api/core";
import { onMounted, ref } from "vue";
import { ArrowUpRight, RefreshCw } from "lucide-vue-next";

type Status = {
  version: string;
  supported: boolean;
  automatic: boolean;
  checked: string | null;
  result: string;
};
const state = ref<Status>();
const pending = ref("");
const error = ref("");

async function run(command: "update_status" | "set_update_auto" | "check_updates" | "open_releases") {
  if (pending.value) return;
  pending.value = command;
  error.value = "";
  try {
    if (command === "open_releases") {
      await invoke(command);
    } else {
      const args = command === "set_update_auto" ? { enabled: !state.value?.automatic } : {};
      state.value = await invoke<Status>(command, args);
    }
  } catch (e) {
    error.value = typeof e === "string" ? e : "操作失败，请稍后重试";
    if (command === "check_updates") {
      state.value = await invoke<Status>("update_status").catch(() => state.value);
    }
  } finally {
    pending.value = "";
  }
}

onMounted(() => run("update_status"));
</script>

<template>
  <div class="card form">
    <h2><RefreshCw />软件更新</h2>
    <div class="pref">
      <div>
        <strong>Charon {{ state?.version }}</strong>
        <p aria-live="polite" :class="{ bad: error }">
          <template v-if="error">{{ error }}</template>
          <template v-else-if="!state">正在读取版本信息…</template>
          <template v-else-if="!state.supported">Linux 请通过发布页手动更新</template>
          <template v-else-if="pending === 'check_updates'">正在检查更新…</template>
          <template v-else>
            {{ state.result || "尚未检查当前版本" }}
            <template v-if="state.checked && state.result">　·　上次检查 {{ state.checked }}</template>
          </template>
        </p>
      </div>
      <button class="btn blue" :disabled="!!pending" @click="run(state ? 'check_updates' : 'update_status')">
        <RefreshCw :size="15" :class="{ spin: pending === 'check_updates' }" />
        {{ !state ? "重新读取" : state.supported ? "检查更新" : "前往下载" }}
      </button>
    </div>
    <div class="pref" v-if="state?.supported">
      <div>
        <strong>自动检查更新</strong>
        <p>窗口可见时每 6 小时检查一次，安装前会征求确认</p>
      </div>
      <button role="switch" aria-label="自动检查更新" :aria-checked="state.automatic"
        :disabled="!!pending" @click="run('set_update_auto')" />
    </div>
    <div class="pref">
      <div>
        <strong>版本记录</strong>
        <p>查看更新内容和各平台安装包</p>
      </div>
      <button class="link" :disabled="!!pending" @click="run('open_releases')">
        前往 GitHub <ArrowUpRight :size="15" />
      </button>
    </div>
  </div>
</template>
