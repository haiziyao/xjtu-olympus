import { computed, ref, shallowRef } from "vue";
export type Entry = {
  id: number;
  started_utc: string;
  method: string;
  domain: string;
  path: string;
  listener: string;
  channel: "Direct" | "WebVPN" | "Unresolved";
  gateway?: string;
  target?: string;
  scheme?: string;
  status?: number;
  elapsed_ms: number;
  response_bytes: number;
  error?: string;
};
export function date(d: Date) {
  return [
    d.getFullYear(),
    String(d.getMonth() + 1).padStart(2, "0"),
    String(d.getDate()).padStart(2, "0"),
  ].join("-");
}
export function clock(d: Date) {
  return d.toTimeString().slice(0, 8);
}
function instant(time: string) {
  // RFC 3339 records can share the same millisecond. Keep sub-ms precision
  // for the clear boundary without depending on the webview's date parser.
  const seconds = Date.parse(time.replace(/\.\d+/, ""));
  if (!Number.isFinite(seconds)) return 0n;
  const fraction = time.match(/\.(\d+)/)?.[1] ?? "";
  return (
    BigInt(seconds) * 1_000_000n + BigInt(fraction.slice(0, 9).padEnd(9, "0"))
  );
}
function row(r: Entry) {
  const timestamp = instant(r.started_utc);
  const t = new Date(Number(timestamp / 1_000_000n));
  return {
    ...r,
    id: [r.started_utc, r.listener, r.id].join("/"),
    timestamp,
    time: clock(t),
    day: date(t),
    host: r.domain,
    channel:
      r.channel === "Direct"
        ? "直连"
        : r.channel === "Unresolved"
          ? "未选择"
          : "WebVPN",
    ms: r.elapsed_ms,
    failed: Boolean(r.error) || !r.status || r.status >= 400,
  };
}
type Row = ReturnType<typeof row>;
function avg(group: Row[]) {
  return Math.round(group.reduce((a, r) => a + r.ms, 0) / group.length);
}
function rate(group: Row[]) {
  return (100 * group.filter((r) => !r.failed).length) / group.length;
}
function trend(group: Row[], metric: (sample: Row[]) => number) {
  if (group.length < 2) return "";
  const bins = Array.from({ length: 24 }, () => [] as Row[]);
  for (const r of group)
    bins[new Date(Number(r.timestamp / 1_000_000n)).getHours()]!.push(r);
  const points = bins.filter((b) => b.length).map(metric);
  if (points.length < 2) return "";
  const low = Math.min(...points),
    span = Math.max(...points) - low;
  return points
    .map(
      (p, i) =>
        (i === 0 ? "M" : "L") +
        ((i * 103) / (points.length - 1)).toFixed(1) +
        " " +
        (span ? 34 - ((p - low) * 28) / span : 20).toFixed(1),
    )
    .join(" ");
}
export function useHistory() {
  const day = ref(date(new Date()));
  const rows = shallowRef<Row[]>([]);
  function replace(entries: Entry[]) {
    day.value = date(new Date());
    const next = entries
      .map(row)
      .sort((a, b) =>
        a.timestamp === b.timestamp ? 0 : a.timestamp > b.timestamp ? -1 : 1,
      );
    if (
      next.length !== rows.value.length ||
      next.some((r, i) => r.id !== rows.value[i]?.id)
    )
      rows.value = next;
  }
  const recent = computed(() => rows.value.filter((r) => r.day === day.value));
  const summary = computed(() => {
    const r = recent.value;
    return {
      count: r.length,
      rate: r.length ? rate(r).toFixed(1) : "—",
      avg: r.length ? avg(r) : "—",
      lines: [trend(r, (g) => g.length), trend(r, rate), trend(r, avg)],
    };
  });
  const search = ref(""),
    kind = ref("全部通道"),
    period = ref("今天"),
    selectedDate = ref(day.value),
    errors = ref(false),
    cutoff = ref(0n),
    archive = ref(false),
    selected = ref("");
  const visible = computed(() =>
    archive.value
      ? rows.value
      : rows.value.filter((r) => r.timestamp > cutoff.value),
  );
  const shown = computed(() => {
    const y = new Date(day.value + "T12:00:00");
    y.setDate(y.getDate() - 1);
    const chosen =
      period.value === "今天"
        ? day.value
        : period.value === "昨天"
          ? date(y)
          : selectedDate.value;
    const query = search.value.toLowerCase().trim();
    return visible.value.filter(
      (r) =>
        (period.value === "全部" || r.day === chosen) &&
        (kind.value === "全部通道" || kind.value === r.channel) &&
        (!errors.value || r.failed) &&
        (!query ||
          [r.host, r.target, r.path, r.listener, r.status]
            .join(" ")
            .toLowerCase()
            .includes(query)),
    );
  });
  const detail = computed(
    () => shown.value.find((r) => r.id === selected.value) || shown.value[0],
  );
  function filter(name = "", history = false) {
    archive.value = history;
    search.value = name;
    kind.value = "全部通道";
    period.value = history ? "全部" : "今天";
    errors.value = false;
    selected.value = "";
  }
  function clear(boundary: string) {
    cutoff.value = instant(boundary);
    filter();
    period.value = "全部";
  }
  return {
    rows,
    replace,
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
    clear,
  };
}
