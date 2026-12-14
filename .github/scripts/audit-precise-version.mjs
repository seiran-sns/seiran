// cargo audit の勧告の修正版（patched の VersionReq の一覧）から、今の版（current）が
// 上がる先の最小の版を選んで標準出力へ出す（無ければ空）。audit-fix-cargo.sh の precise モードで、
// `cargo update -p <crate>@<今の版> --precise <この版>` に渡す。
//
//   node audit-precise-version.mjs <current> <patched>...
//
// 選ぶのは、今の版より新しく、今の版と互換（1.x 以降はメジャー、0.x はマイナー、0.0.x はパッチが
// 同じ）で、patched のどれかを満たす版のうち、各 patched の下限（>=X・^X・~X・=X）のなかで最小のもの。
// 下限そのものが公開されていない版だと cargo 側が失敗する（その crate は直さず DM で知らせる）。
const parse = (v) => {
  const [maj = 0, min = 0, pat = 0] = v.split("-")[0].split(".").map((n) => Number.parseInt(n, 10) || 0);
  return [maj, min, pat];
};
const cmp = (a, b) => a[0] - b[0] || a[1] - b[1] || a[2] - b[2];
const compat = (a, b) => (a[0] > 0 ? a[0] === b[0] : a[1] > 0 ? a[0] === b[0] && a[1] === b[1] : cmp(a, b) === 0);

const comparators = (req) =>
  req.split(",").map((c) => {
    const m = c.trim().match(/^(>=|<=|>|<|=|\^|~)?\s*(\d[\w.+-]*)$/);
    return m ? { op: m[1] ?? "^", v: parse(m[2]) } : null;
  });

const satisfies = (v, cs) =>
  cs.every((c) => {
    const d = cmp(v, c.v);
    switch (c.op) {
      case ">=": return d >= 0;
      case ">": return d > 0;
      case "<": return d < 0;
      case "<=": return d <= 0;
      case "=": return d === 0;
      case "~": return d >= 0 && v[0] === c.v[0] && v[1] === c.v[1];
      default: return d >= 0 && compat(c.v, v);
    }
  });

const [currentStr, ...patched] = process.argv.slice(2);
const current = parse(currentStr);
let best = null;
for (const req of patched) {
  const cs = comparators(req);
  if (cs.some((c) => c === null)) continue;
  const lower = cs.find((c) => [">=", "^", "~", "="].includes(c.op));
  if (!lower || cmp(lower.v, current) <= 0 || !compat(current, lower.v)) continue;
  if (!satisfies(lower.v, cs)) continue;
  if (!best || cmp(lower.v, best) < 0) best = lower.v;
}
if (best) console.log(best.join("."));
