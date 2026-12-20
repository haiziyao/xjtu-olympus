<script setup lang="ts">
import { ref } from 'vue'
import { Eye, EyeOff, LockKeyhole, UserRound } from 'lucide-vue-next'

const username = defineModel<string>('username', { required: true })
const password = defineModel<string>('password', { required: true })
const remember = defineModel<boolean>('remember', { required: true })
const props = defineProps<{ hasSaved: boolean; busy: boolean; message: string }>()
const emit = defineEmits<{ submit: [] }>()
const visible = ref(false)
const secret = ref<HTMLInputElement>()

function submit() {
  if (props.busy) return
  visible.value = false
  emit('submit')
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
      <h1 id="login-title">账号登录</h1>
      <p class="subtitle">使用西安交通大学统一身份认证账号</p>
      <label class="field" for="login-account">
        <UserRound :size="18" aria-hidden="true" />
        <input
          id="login-account"
          v-model="username"
          aria-label="学号 / 工号"
          placeholder="学号 / 工号"
          type="text"
          autocomplete="username"
          autocapitalize="off"
          spellcheck="false"
          :disabled="busy"
          @input="password = ''; visible = false"
          @keydown.enter="nextField"
        />
      </label>
      <div class="field" @click.self="secret?.focus()">
        <LockKeyhole :size="18" aria-hidden="true" />
        <input
          ref="secret"
          v-model="password"
          aria-label="密码"
          :placeholder="hasSaved ? '已保存密码' : '密码'"
          :type="visible ? 'text' : 'password'"
          autocomplete="off"
          :disabled="busy"
        />
        <button
          type="button"
          class="eye"
          :aria-label="visible ? '隐藏密码' : '显示密码'"
          :disabled="busy || !password"
          @click="visible = !visible"
        >
          <component :is="visible ? EyeOff : Eye" :size="17" />
        </button>
      </div>
      <label class="remember">
        <input v-model="remember" type="checkbox" :disabled="busy" />
        记住账号和密码 <span>明文保存在本机</span>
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
  height: 100%;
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
  position: relative;
  justify-self: center;
  width: min(305px, calc(100% - 64px));
  color: #1b2b46;
}
.login h1 {
  font-size: 25px;
  font-weight: 650;
  line-height: 34px;
  letter-spacing: .2px;
  color: #152440;
}
.subtitle {
  margin: 5px 0 23px;
  font-size: 13px;
  line-height: 19px;
  color: #63728a;
}
.field {
  display: flex;
  align-items: center;
  gap: 10px;
  height: 43px;
  padding: 0 13px;
  color: #74849e;
  background: #fafbfd;
  border: 1px solid #d7dfeb;
  border-radius: 9px;
}
.field > svg { pointer-events: none; }
.field + .field { margin-top: 14px; }
.field:focus-within {
  color: var(--blue);
  border-color: #4287f8;
  box-shadow: 0 0 0 3px #287bff12;
  background: white;
}
.field input {
  min-width: 0;
  flex: 1;
  width: 100%;
  height: 100%;
  padding: 0;
  background: transparent;
  border: 0;
  outline: none;
  font-size: 14px;
  color: #1c2e49;
}
.field input::placeholder { color: #79879b; opacity: 1; }
.field input[type=password]:not(:placeholder-shown) {
  font-size: 12px;
  letter-spacing: 2px;
}
.eye {
  width: 32px;
  height: 36px;
  margin-right: -7px;
  color: #74849e;
}
.eye:disabled { opacity: 1; cursor: default; }
.remember {
  display: flex;
  gap: 7px;
  align-items: center;
  margin: 16px 0 21px;
  line-height: 19px;
  font-size: 13px;
  color: #394a64;
  cursor: pointer;
  user-select: none;
}
.remember span { margin-left: auto; font-size: 12px; color: #73819a; }
.remember input { width: 15px; height: 15px; margin: 0; accent-color: var(--blue); }
.login button[type=submit] {
  width: 100%;
  height: 43px;
  border-radius: 9px;
  font-size: 15px;
  font-weight: 600;
  color: white;
  background: var(--blue);
}
.login button[type=submit]:enabled:hover { background: #1158d1; }
.login button[type=submit]:enabled:active { background: #0d4dbb; }
.login [role=status] {
  position: absolute;
  inset: 100% 0 auto;
  max-height: 40px;
  line-height: 18px;
  margin-top: 9px;
  font-size: 12px;
  color: #bd3246;
  overflow: auto;
  overscroll-behavior: none;
  overflow-wrap: anywhere;
}
@media(max-width: 650px) {
  .login { grid-template-columns: 1fr; }
  .scene { display: none; }
}
</style>
