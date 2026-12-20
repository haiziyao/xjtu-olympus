<script setup lang="ts">
import { ref } from 'vue'

const username = defineModel<string>('username', { required: true })
const password = defineModel<string>('password', { required: true })
const remember = defineModel<boolean>('remember', { required: true })
const props = defineProps<{ hasSaved: boolean; busy: boolean; message: string }>()
const emit = defineEmits<{ submit: [] }>()
const secret = ref<HTMLInputElement>()

function submit() {
  if (!props.busy) emit('submit')
}

function nextField(event: KeyboardEvent) {
  if (event.isComposing) return
  event.preventDefault()
  if (!password.value && !props.hasSaved) secret.value?.focus()
  else submit()
}
</script>

<template>
  <div class="login">
    <div class="scene" aria-hidden="true">Charon</div>
    <form :aria-busy="busy" aria-labelledby="login-title" @submit.prevent="submit">
      <h1 id="login-title">登录 Charon</h1>
      <label class="field">
        <img src="./login-user.svg" alt="" />
        <input
          v-model="username"
          aria-label="学号 / 工号"
          placeholder="学号 / 工号"
          type="text"
          autocomplete="username"
          autocapitalize="off"
          spellcheck="false"
          :disabled="busy"
          @input="password = ''"
          @keydown.enter="nextField"
        />
      </label>
      <label class="field">
        <img src="./login-lock.svg" alt="" />
        <input
          ref="secret"
          v-model="password"
          aria-label="密码"
          :placeholder="hasSaved ? '已保存密码' : '密码'"
          type="password"
          autocomplete="off"
          :disabled="busy"
        />
      </label>
      <label class="remember">
        <input v-model="remember" type="checkbox" :disabled="busy" />
        记住账号和密码（本机明文保存）
      </label>
      <button type="submit" :disabled="busy">{{ busy ? '登录中…' : '登录' }}</button>
      <p role="status">{{ message }}</p>
    </form>
  </div>
</template>

<style scoped>
.login {
  display: grid;
  grid-template-columns: 1fr 1fr;
  min-height: 100vh;
  background: white;
  align-items: center;
}
.scene {
  align-self: stretch;
  background: url('./sailing.png') center / cover;
  color: white;
  font-size: 46px;
  font-weight: 700;
  line-height: 60px;
  padding: max(14px, calc(50vh - 152px)) 0 0 14.57%;
  user-select: none;
}
.login form {
  justify-self: center;
  width: min(320px, calc(100% - 48px));
  transform: translateX(2.5px);
  padding: 16px 0 0;
}
.login h1 {
  font-size: 34px;
  font-weight: 700;
  line-height: 46px;
  color: #14182d;
  margin: 0 0 22px;
}
.field {
  display: block;
  position: relative;
}
.field + .field {
  margin-top: 18px;
}
.field img {
  position: absolute;
  left: 14px;
  top: 8px;
  width: 24px;
  height: 24px;
  pointer-events: none;
}
.field input {
  width: 100%;
  height: 41px;
  padding: 0 12px 0 51px;
  border: 1px solid #b7bfd1;
  border-radius: 6px;
  font-size: 18px;
  color: #343c52;
  outline: none;
}
.field input:focus { border-color: #287bff; }
.field input:disabled { background: #f6f8fc; }
.field input::placeholder { color: #565f74; opacity: 1; }
.field input[type=password]:not(:placeholder-shown) {
  font-size: 12px;
  letter-spacing: 2px;
}
.remember {
  display: flex;
  align-items: center;
  gap: 8px;
  margin: 8px 0 11px;
  width: fit-content;
  height: 38px;
  font-size: 15px;
  color: #495470;
  cursor: pointer;
  user-select: none;
}
.remember input {
  width: 18px;
  height: 18px;
  margin: 0;
  accent-color: #2477ff;
}
.login button {
  width: 100%;
  height: 44px;
  border-radius: 7px;
  font-size: 20px;
  font-weight: 600;
  color: white;
  background: #287cff;
}
.login button:enabled:hover { background: #196dee; }
.login button:enabled:active { background: #155ed5; }
.login button:disabled { background: #78aafa; opacity: 1; }
.login p {
  display: flex;
  align-items: center;
  margin: 3px 0 0;
  min-height: 42px;
  font-size: 14px;
  color: #bd3246;
  overflow-wrap: anywhere;
}
@media(max-width: 650px) {
  .login { grid-template-columns: 1fr; }
  .scene { display: none; }
}
</style>
