<script setup lang="ts">
import { computed, ref, onMounted, onUnmounted, shallowRef } from "vue";
import { invoke } from "@tauri-apps/api/core";
import {
  LayoutDashboard,
  ListTree,
  Settings2,
  PanelLeftClose,
  RefreshCw,
  ArrowUpRight,
  Power,
  Search,
  ChevronRight,
  Globe2,
  MessagesSquare,
  Compass,
  Eye,
  EyeOff,
  Archive,
  Eraser,
  Activity,
  Timer,
  ShieldCheck,
  HardDrive,
  X,
  UserRound,
  Server,
  LogOut,
} from "lucide-vue-next";
import Login from "./Login.vue";
import Updates from "./Updates.vue";
import { clock, useHistory, type Entry } from "./history";

type Account = {
  username: string;
  remember: boolean;
  hasSaved: boolean;
  automatic: boolean;
  autostart: boolean;
  atlasAddress: string;
  warning: string;
  loggedIn: boolean;
};
type Browser = {
  phase: "off" | "starting" | "on" | "stopping";
  address: string;
  error: string;
};
type Site = {
  domain: string;
  instances: number;
  supported: boolean;
  healthy: boolean | null;
  channel: string;
  ms: number | null;
};
const tabs = ["概览", "请求日志", "设置"],
  page = ref(0),
  section = ref(0);
const settings = ["账号与启动", "Atlas 服务", "日志管理", "软件更新"];
const message = ref(""),
  loginError = ref(""),
  busy = ref(true),
  loggedIn = ref(false);
const loginName = ref(""),
  loginSecret = ref(""),
  loginRemember = ref(true),
  hasSaved = ref(false);
const defaultUrl = "https://atlas.xjtu-launcher.cn",
  url = ref(defaultUrl),
  urlSaved = ref(defaultUrl),
  user = ref(""),
  password = ref(""),
  show = ref(false),
  remember = ref(false),
  auto = ref(false),
  startup = ref(false),
  refresh = ref(localStorage.getItem("refresh") !== "off");
const testing = ref(false),
  tick = ref<Date>(),
  sites = shallowRef<Site[]>([]),
  probeError = ref("");
const browser = ref<Browser>({ phase: "off", address: "", error: "" }),
  switching = ref(false);
const connected = computed(() => browser.value.phase === "on");
const changing = computed(
  () =>
    switching.value || ["starting", "stopping"].includes(browser.value.phase),
);
const status = {
  off: "未接入",
  starting: "正在接入",
  on: "已接入",
  stopping: "正在停止",
};
const information = computed(() => {
  const b = browser.value;
  if (b.error) return b.error;
  switch (b.phase) {
    case "on":
      return b.address + "　·　分域 DNS 和 HTTPS 已就绪";
    case "starting":
      return "等待系统授权与 HTTPS 自检";
    case "stopping":
      return "正在恢复系统配置";
    default:
      return "启动后可通过浏览器访问 hub.xjtu.cn 下的服务";
  }
});
const {
  summary,
  search,
  kind,
  period,
  selectedDate,
  errors,
  cutoff,
  archive,
  selected,
  visible,
  shown,
  detail,
  filter,
  replace,
  clear: discard,
} = useHistory();
const confirming = ref(false),
  deleting = ref(false);
const stats = computed(() => [
  {
    name: "今日请求",
    value: summary.value.count,
    unit: "次",
    color: "#2870f5",
    icon: Activity,
  },
  {
    name: "请求成功率",
    value: summary.value.rate,
    unit: "%",
    color: "#099b77",
    icon: ShieldCheck,
  },
  {
    name: "平均耗时",
    value: summary.value.avg,
    unit: "ms",
    color: "#7c62d9",
    icon: Timer,
  },
]);
const online = computed(() => sites.value.filter((s) => s.healthy).length);
// Presentation only. The Atlas catalog controls which rows are present.
const labels = new Map([
  ["openlife", "OpenLife"],
  ["chat", "Chat"],
  ["welcome", "Welcome"],
]);
function siteName(host: string) {
  const label = host.split(".")[0] || host;
  return labels.get(label) ?? label;
}
function siteIcon(host: string) {
  return host.startsWith("welcome.")
    ? Compass
    : host.startsWith("chat.")
      ? MessagesSquare
      : Globe2;
}

let nextCatalogRefresh = 0;
let loadingCatalog = false;
async function refreshCatalog() {
  if (testing.value || loadingCatalog || !connected.value || Date.now() < nextCatalogRefresh) return;
  nextCatalogRefresh = Date.now() + 15_000;
  loadingCatalog = true;
  const id = epoch, previous = sites.value;
  try {
    const rows = await invoke<Site[]>("catalog_sites");
    if (epoch !== id || !connected.value || testing.value || previous !== sites.value) return;
    const old = new Map(previous.map((s) => [s.domain, s]));
    sites.value = rows.map((site) => {
      const last = old.get(site.domain);
      return last && last.instances === site.instances ? last : site;
    });
  } catch {
    // Keep the previous probe results on transient catalog failures.
  } finally {
    loadingCatalog = false;
  }
}
let confirmationTimer: number,
  timer: number,
  interval: number,
  epoch = 0,
  revision = 0;
function notify(v: string) {
  message.value = v;
  clearTimeout(timer);
  timer = window.setTimeout(() => (message.value = ""), 4400);
}
function errorMessage(err: unknown) {
  return typeof err === "string" ? err : "操作未完成，请重试";
}
async function account(command: string, args?: Record<string, unknown>) {
  if (busy.value && command !== "bootstrap") return;
  busy.value = true;
  loginError.value = "";
  try {
    const a = await invoke<Account>(command, args);
    const changed = loggedIn.value !== a.loggedIn;
    const switchView = changed || command === "bootstrap";
    if (switchView) {
      browser.value = { phase: "off", address: "", error: "" };
      epoch++;
      revision++;
      replace([]);
      filter();
      cutoff.value = 0n;
      testing.value = false;
      sites.value = [];
      probeError.value = "";
      tick.value = undefined;
      page.value = 0;
      changeSetting(0);
      message.value = "";
      loginName.value = a.username;
      loginSecret.value = "";
      loginRemember.value = a.remember;
    }
    user.value = a.username;
    remember.value = hasSaved.value = a.hasSaved;
    startup.value = a.autostart;
    auto.value = a.automatic;
    if (switchView || command === "save_atlas")
      urlSaved.value = url.value = a.atlasAddress || defaultUrl;
    loggedIn.value = a.loggedIn;
    if (switchView) {
      try {
        await invoke("resize_view", { dashboard: a.loggedIn });
      } catch {
        notify("无法调整窗口尺寸");
      }
      if (a.loggedIn) {
        void poll(true);
        void test();
      }
    }
    if (a.warning) {
      if (a.loggedIn) notify(a.warning);
      else loginError.value = a.warning;
    } else if (command === "save_account")
      notify(a.hasSaved ? "登录凭据已保存" : "已清除登录凭据");
    else if (command === "save_atlas") {
      notify("Atlas 配置已保存");
      void test();
    }
  } catch (e) {
    if (loggedIn.value) notify(errorMessage(e));
    else loginError.value = errorMessage(e);
  } finally {
    busy.value = false;
  }
}
function submit() {
  if (busy.value) return;
  void account("login", {
    username: loginName.value.trim(),
    password: loginSecret.value,
    remember: loginRemember.value,
  });
  loginSecret.value = "";
}
function saveUser() {
  if (busy.value) return;
  if (!user.value.trim() || !password.value)
    return notify("请填写当前登录账号和密码");
  void account("save_account", {
    username: user.value.trim(),
    password: password.value,
    remember: true,
  });
  password.value = "";
  show.value = false;
}
function toggleRemember() {
  if (remember.value) {
    void account("save_account", {
      username: loginName.value.trim(),
      password: "",
      remember: false,
    });
    password.value = "";
    show.value = false;
  } else saveUser();
}
function saveUrl() {
  if (busy.value || testing.value) return;
  if (browser.value.phase !== "off")
    return notify("请先停止浏览器接入，再修改服务地址");
  try {
    const a = new URL(url.value);
    if (
      a.protocol !== "https:" ||
      a.username ||
      a.password ||
      a.search ||
      a.hash
    )
      throw 0;
    const address = a.href.replace(/\/$/, "");
    void account("save_atlas", { address });
  } catch {
    notify("请输入有效的 HTTPS 服务地址");
  }
}
async function test() {
  if (testing.value || !loggedIn.value) return;
  const id = epoch;
  testing.value = true;
  probeError.value = "";
  try {
    const result = await invoke<{ sites: Site[]; warning: string }>("probe");
    if (id !== epoch) return;
    sites.value = result.sites;
    probeError.value = result.warning;
    tick.value = new Date();
  } catch (e) {
    if (id === epoch) {
      sites.value = [];
      probeError.value = errorMessage(e);
    }
  } finally {
    if (id === epoch) {
      testing.value = false;
      void loadLogs();
    }
  }
}
async function loadLogs() {
  if (deleting.value || !loggedIn.value) return;
  const id = ++revision;
  try {
    const data = await invoke<Entry[]>("logs");
    if (id === revision) replace(data);
  } catch (e) {
    if (id === revision) notify(errorMessage(e));
  }
}
let polling = false;
async function poll(force = false) {
  if (!loggedIn.value || (polling && !force)) return;
  polling = true;
  const id = epoch,
    before = browser.value;
  try {
    if (!switching.value) {
      const b = await invoke<Browser>("browser_status");
      if (id === epoch && !switching.value && before === browser.value)
        browser.value = b;
    }
  } catch (e) {
    if (id === epoch) notify(errorMessage(e));
  } finally {
    if (id === epoch) void refreshCatalog();
    if (id === epoch && (refresh.value || force)) await loadLogs();
    polling = false;
  }
}
async function toggleBrowser() {
  if (changing.value || busy.value) return;
  switching.value = true;
  try {
    browser.value = await invoke<Browser>(
      connected.value ? "stop_browser" : "start_browser",
    );
  } catch (e) {
    notify(errorMessage(e));
  } finally {
    switching.value = false;
    void poll();
  }
}
function logs(name = "") {
  filter(name);
  page.value = 1;
  void loadLogs();
}
async function clear() {
  try {
    const time = await invoke<string>("clear_view");
    confirming.value = false;
    discard(time);
    page.value = 1;
    notify("已清空视图，仅显示此后的请求");
    void loadLogs();
  } catch (e) {
    notify(errorMessage(e));
  }
}
function openArchive() {
  confirming.value = false;
  filter("", true);
  page.value = 1;
  void loadLogs();
}
async function removeLogs() {
  if (deleting.value) return;
  if (!confirming.value) {
    confirming.value = true;
    clearTimeout(confirmationTimer);
    confirmationTimer = window.setTimeout(() => {
      confirming.value = false;
    }, 8000);
    return;
  }
  deleting.value = true;
  revision++;
  try {
    await invoke("delete_logs");
    replace([]);
    notify("本地日志已删除");
  } catch (e) {
    notify(errorMessage(e));
  } finally {
    confirming.value = deleting.value = false;
    void loadLogs();
  }
}
function toggleRefresh() {
  refresh.value = !refresh.value;
  localStorage.setItem("refresh", refresh.value ? "on" : "off");
  if (refresh.value) void loadLogs();
}
function changeSetting(n: number) {
  confirming.value = false;
  password.value = "";
  show.value = false;
  section.value = n;
}
function navigate(i: number) {
  if (archive.value && i === 1) logs();
  if (i !== 2) changeSetting(0);
  page.value = i;
}
async function background() {
  password.value = "";
  show.value = false;
  try {
    await invoke("enter_service");
  } catch (e) {
    notify(errorMessage(e));
  }
}
onMounted(() => {
  void account("bootstrap");
  interval = window.setInterval(() => void poll(), 2000);
});
onUnmounted(() => {
  clearInterval(interval);
  clearTimeout(confirmationTimer);
  clearTimeout(timer);
  epoch++;
  revision++;
});
</script>
<template>
  <Login
    v-if="!loggedIn"
    v-model:username="loginName"
    v-model:password="loginSecret"
    v-model:remember="loginRemember"
    :busy="busy"
    :message="loginError"
    :has-saved="hasSaved && user === loginName.trim()"
    @submit="submit"
  />
  <div v-else class="shell">
    <aside>
      <div class="brand"><img src="./day.png" />Charon</div>
      <nav>
        <button
          v-for="(name, i) in tabs"
          :class="{ active: page === i }"
          @click="navigate(i)"
        >
          <component
            :is="[LayoutDashboard, ListTree, Settings2][i]"
            :size="18"
          />{{ name }}
        </button>
      </nav>
      <div class="bottom">
        <button
          @click="background"
          title="隐藏窗口，点击菜单栏或托盘图标重新打开"
        >
          <PanelLeftClose :size="18" />进入服务模式
        </button>
      </div>
    </aside>
    <main>
      <header>
        <h1>{{ page === 1 && archive ? "日志归档" : tabs[page] }}</h1>
        <template v-if="page === 0"
          ><small class="right">{{
            tick ? "上次检测 " + clock(tick) : ""
          }}</small
          ><button class="btn" @click="test">
            <RefreshCw :size="15" :class="{ spin: testing }" />{{
              testing ? "检测中" : "重新检测"
            }}
          </button></template
        >
        <template v-if="page === 1"
          ><button class="btn right" v-if="archive" @click="logs()">
            返回实时请求</button
          ><button class="btn right" v-else @click="openArchive">
            <Archive :size="15" />查看归档</button
          ><button
            class="btn"
            @click="
              page = 2;
              changeSetting(2);
            "
          >
            <HardDrive :size="15" />日志管理
          </button></template
        >
      </header>
      <template v-if="page === 0">
        <div class="connection card">
          <div class="power" :class="{ off: !connected }">
            <Power :size="24" />
          </div>
          <div>
            <strong>浏览器{{ status[browser.phase] }}</strong>
            <p :class="{ bad: browser.error }">{{ information }}</p>
          </div>
          <button
            class="btn right"
            :disabled="changing || busy"
            :class="{ blue: !connected }"
            @click="toggleBrowser"
          >
            {{ changing ? "处理中…" : connected ? "停止接入" : "启动接入" }}
          </button>
        </div>
        <div class="stats">
          <div
            v-for="(s, i) in stats"
            class="card stat"
            :style="{ '--c': s.color }"
          >
            <div class="label">
              <component :is="s.icon" :size="16" />{{ s.name }}
            </div>
            <div class="number">
              {{ s.value }}<em>{{ s.unit }}</em>
            </div>
            <svg viewBox="0 0 104 40" class="spark" aria-hidden="true">
              <defs>
                <linearGradient :id="'g' + i" x2="0" y2="1">
                  <stop stop-color="currentColor" stop-opacity=".18" />
                  <stop offset="1" stop-color="currentColor" stop-opacity="0" />
                </linearGradient>
              </defs>
              <path
                v-for="fill in [true, false]"
                :d="
                  summary.lines[i]
                    ? summary.lines[i] + (fill ? ' L103 40 H0 Z' : '')
                    : ''
                "
                :stroke="fill ? 'none' : 'currentColor'"
                stroke-linejoin="round"
                stroke-width="2"
                :fill="fill ? 'url(#g' + i + ')' : 'none'"
              />
            </svg>
          </div>
        </div>
        <div class="card sites">
          <div class="bar">
            <h2>Atlas 服务站点</h2>
            <span class="pill green"
              >{{ online }} / {{ sites.length }} 在线</span
            ><button class="link right" @click="logs()">
              查看请求日志 <ArrowUpRight :size="15" />
            </button>
          </div>
          <div class="site head">
            <span>站点 / 域名</span><span>Atlas 注册</span><span>访问检测</span
            ><span>通道</span><span>耗时</span><span></span>
          </div>
          <div class="site-list">
            <div v-if="probeError || !sites.length" class="report">
              {{
                probeError ||
                (testing
                  ? "正在读取 Atlas 服务目录并检测站点…"
                  : "没有可显示的站点")
              }}
            </div>
            <button
              class="site body"
              v-for="(s, i) in sites"
              :key="s.domain"
              @click="logs(s.domain)"
            >
              <div class="who">
                <span class="badge" :class="'b' + (i % 3)"
                  ><component :is="siteIcon(s.domain)" :size="19"
                /></span>
                <div>
                  <strong>{{ siteName(s.domain) }}</strong>
                  <p>{{ s.domain }}</p>
                </div>
              </div>
              <span>{{ s.instances }} 个实例</span
              ><span
                :class="{
                  ok: s.healthy && !testing,
                  bad: s.healthy === false && !testing,
                }"
                ><i v-if="s.healthy && !testing" />{{
                  !s.supported
                    ? "未接入"
                    : testing
                      ? "检测中"
                      : s.healthy == null
                        ? "未检测"
                        : s.healthy
                          ? "可访问"
                          : "不可访问"
                }}</span
              ><span>{{ s.channel || "—" }}</span
              ><span>{{ testing || s.ms == null ? "—" : s.ms + " ms" }}</span
              ><ChevronRight :size="16" />
            </button>
          </div>
        </div>
      </template>
      <template v-else-if="page === 1">
        <div class="filters">
          <div class="segment">
            <button
              v-for="k in ['今天', '昨天', '全部', '指定日期']"
              :class="{ current: period === k }"
              @click="period = k"
            >
              {{ k }}
            </button>
          </div>
          <input
            v-if="period === '指定日期'"
            type="date"
            v-model="selectedDate"
          />
          <select v-model="kind">
            <option>全部通道</option>
            <option>直连</option>
            <option>WebVPN</option></select
          ><label><input type="checkbox" v-model="errors" />仅看错误</label>
          <button
            v-if="!archive"
            class="btn right"
            @click="clear"
            title="清空所有筛选下的旧请求，保留磁盘归档"
          >
            <Eraser :size="15" />清空视图
          </button>
        </div>
        <div class="query">
          <Search :size="16" /><input
            v-model="search"
            placeholder="搜索域名、路径、IP 或状态码"
          /><button v-if="search" @click="search = ''"><X :size="15" /></button
          ><small>{{ shown.length }} 条请求</small>
        </div>
        <div class="split card">
          <div class="table">
            <div class="log head">
              <span>时间</span><span>请求</span><span>通道</span
              ><span>状态</span><span>耗时</span>
            </div>
            <button
              v-for="r in shown"
              :key="r.id"
              class="log"
              :class="{ chosen: r.id === detail?.id }"
              @click="selected = r.id"
            >
              <span>{{ r.time }}</span>
              <div>
                <strong>{{ r.host }}</strong>
                <p>{{ r.method }} {{ r.path }}</p>
              </div>
              <span>{{ r.channel }}</span
              ><span :class="!r.failed ? 'ok' : 'bad'">{{
                r.status ?? "—"
              }}</span
              ><span>{{ r.ms }} ms</span>
            </button>
            <div v-if="!shown.length" class="empty">
              <template v-if="!archive && cutoff && !visible.length"
                ><Activity :size="26" />
                <h3>等待新请求</h3>
                <p>只显示清空之后的请求，历史记录保存在日志归档中。</p>
                <button class="link" @click="test" :disabled="testing">
                  {{ testing ? "检测中…" : "重新检测服务" }}
                </button></template
              ><template v-else>暂无符合条件的请求</template>
            </div>
          </div>
          <div class="details">
            <h2>请求详情</h2>
            <template v-if="detail"
              ><div class="path">
                <span>{{ detail.method }}</span> {{ detail.path }}
              </div>
              <dl>
                <template
                  v-for="(v, k) in {
                    请求时间: detail.day + ' ' + detail.time,
                    访问域名: detail.host,
                    路由通道: detail.channel,
                    目标地址: detail.target || '—',
                    网关: detail.gateway || '—',
                    本地入口: detail.listener,
                    响应状态: detail.status ?? '—',
                    响应大小: detail.response_bytes + ' B',
                    耗时: detail.ms + ' ms',
                  }"
                  ><dt>{{ k }}</dt>
                  <dd>{{ v }}</dd></template
                >
              </dl>
              <div class="error" v-if="detail.failed">
                {{
                  detail.error ||
                  (detail.status ? "HTTP " + detail.status : "未收到响应")
                }}
              </div></template
            >
            <p v-else>选择一条请求查看详情</p>
          </div>
        </div>
      </template>
      <template v-else>
        <div class="settingsnav">
          <button
            class="right logout"
            :disabled="busy || changing"
            @click="account('logout')"
          >
            <LogOut :size="15" />退出登录</button
          ><button
            v-for="(s, i) in settings"
            :class="{ on: section === i }"
            @click="changeSetting(i)"
          >
            {{ s }}
          </button>
        </div>
        <div class="forms">
          <template v-if="section === 0">
            <div class="card form">
              <h2><UserRound />账号与密码</h2>
              <div class="inputs">
                <div>
                  <b>学号 / 工号</b><input v-model="user" autocomplete="off" />
                </div>
                <div>
                  <b>密码</b>
                  <div class="pass">
                    <input
                      autocomplete="new-password"
                      :type="show ? 'text' : 'password'"
                      v-model="password"
                      placeholder="输入当前账号密码"
                    /><button @click="show = !show">
                      <EyeOff v-if="show" /><Eye v-else />
                    </button>
                  </div>
                </div>
                <button class="btn blue" :disabled="busy" @click="saveUser">
                  保存账号
                </button>
              </div>
              <div class="pref">
                <div>
                  <strong>记住账号和密码</strong>
                  <p>账号和密码以明文保存在用户配置目录的 charon-account.toml 中</p>
                </div>
                <button
                  role="switch"
                  :aria-checked="remember"
                  :disabled="busy"
                  @click="toggleRemember"
                />
              </div>
            </div>
            <div class="card form">
              <h2><Power />启动方式</h2>
              <div class="pref">
                <div>
                  <strong>开机自启动</strong>
                  <p>登录操作系统后启动 Charon</p>
                </div>
                <button
                  role="switch"
                  :aria-checked="startup"
                  :disabled="busy"
                  @click="account('set_autostart', { enabled: !startup })"
                />
              </div>
              <div class="pref">
                <div>
                  <strong>自动登录</strong>
                  <p>
                    {{
                      remember
                        ? "使用已保存的账号登录，失败后返回登录页"
                        : "请先保存账号和密码"
                    }}
                  </p>
                </div>
                <button
                  role="switch"
                  :disabled="!remember || busy"
                  :aria-checked="auto"
                  @click="account('set_auto_login', { enabled: !auto })"
                />
              </div>
            </div>
          </template>
          <div v-else-if="section === 1" class="card form">
            <h2><Server />Atlas 服务发现</h2>
            <p>当前地址　{{ urlSaved }}</p>
            <b>服务地址</b><input v-model="url" />
            <div class="actions">
              <button
                class="btn"
                @click="url = defaultUrl"
              >
                恢复默认地址</button
              ><button
                class="btn blue"
                :disabled="busy || testing"
                @click="saveUrl"
              >
                保存配置
              </button>
            </div>
          </div>
          <Updates v-else-if="section === 3" />
          <div v-else class="card form">
            <h2><HardDrive />日志管理</h2>
            <div class="pref">
              <div>
                <strong>自动刷新</strong>
                <p>每 2 秒读取一次最新请求</p>
              </div>
              <button
                role="switch"
                :aria-checked="refresh"
                @click="toggleRefresh"
              />
            </div>
            <div class="pref">
              <div>
                <strong>清空当前视图</strong>
                <p>只看此后的请求，保留历史归档</p>
              </div>
              <button
                class="btn"
                @click="
                  page = 1;
                  clear();
                "
              >
                清空视图
              </button>
            </div>
            <div class="pref">
              <div>
                <strong>本地日志文件</strong>
                <p>包含历史请求和轮转备份</p>
              </div>
              <button class="link right" @click="openArchive">查看归档</button
              ><button
                v-if="confirming"
                class="btn"
                @click="confirming = false"
              >
                取消</button
              ><button class="btn bad" :disabled="deleting" @click="removeLogs">
                {{ confirming ? "确认永久删除日志及备份" : "删除日志文件" }}
              </button>
            </div>
          </div>
        </div>
      </template>
    </main>
    <div v-if="message" class="toast">{{ message }}</div>
  </div>
</template>
