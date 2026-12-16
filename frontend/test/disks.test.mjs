// 硬碟清單暫存（disks.ts）的測試：用假的 fetch 數請求次數，用 Node 的假時鐘測過期。
// 測試的是 tsc 編譯後的輸出，所以 `npm test` 會先執行 tsc。

import { beforeEach, test } from "node:test";
import assert from "node:assert/strict";

// i18n.js 載入時會設定 <html lang>：Node 沒有 document，給一個最小的替代品
globalThis.document = { documentElement: {} };

/** 網址 → 被請求了幾次 */
const calls = new Map();
/** 下一個請求要不要失敗 */
let failNext = false;

globalThis.fetch = async (url, init = {}) => {
  const key = `${init.method ?? "GET"} ${url}`;
  calls.set(key, (calls.get(key) ?? 0) + 1);
  if (failNext) {
    failNext = false;
    return Response.json({ error: "Internal server error" }, { status: 500 });
  }
  if (url === "/api/mounts") {
    return Response.json([{ id: 2, name: "Disk2", writable: true }]);
  }
  if (url === "/api/admin/storage") {
    return Response.json({ volumes: [], users: [], moves: [] });
  }
  return new Response(null, { status: 204 });
};

const { api } = await import("../public/js/api.js");
const { forgetDisks, myMounts, storageOverview } = await import("../public/js/disks.js");

const count = (url) => calls.get(`GET ${url}`) ?? 0;

beforeEach(() => {
  forgetDisks();
  calls.clear();
  failNext = false;
});

test("同時的請求共用同一次，一分鐘內重複使用，之後重新取得", async (t) => {
  t.mock.timers.enable({ apis: ["Date"], now: 1_000_000 });

  const [a, b] = await Promise.all([myMounts(), myMounts()]);
  assert.equal(count("/api/mounts"), 1);
  assert.equal(a, b);
  assert.equal(a[0].name, "Disk2");

  t.mock.timers.tick(59_000);
  await myMounts();
  assert.equal(count("/api/mounts"), 1);

  t.mock.timers.tick(1_000);
  await myMounts();
  assert.equal(count("/api/mounts"), 2);
});

test("時鐘被往回調時不會一直用舊的", async (t) => {
  t.mock.timers.enable({ apis: ["Date"], now: 10_000_000 });
  await myMounts();
  t.mock.timers.setTime(1_000_000);
  await myMounts();
  assert.equal(count("/api/mounts"), 2);
});

test("管理員和成員的清單分開暫存", async () => {
  await Promise.all([myMounts(), storageOverview(), storageOverview()]);
  assert.equal(count("/api/mounts"), 1);
  assert.equal(count("/api/admin/storage"), 1);
});

test("管理操作成功之後重新取得，一般的檔案操作不影響", async () => {
  await storageOverview();
  await api.post("/api/files/copy", { path: "a", parent: "" });
  await api.delete("/api/files?path=a");
  await storageOverview();
  assert.equal(count("/api/admin/storage"), 1);

  await api.put("/api/admin/storage/2/mounts", { grants: [] });
  await storageOverview();
  assert.equal(count("/api/admin/storage"), 2);
});

test("失敗的管理操作不清掉暫存", async () => {
  await storageOverview();
  failNext = true;
  await assert.rejects(api.post("/api/admin/storage", { name: "x", path: "/x" }));
  await storageOverview();
  assert.equal(count("/api/admin/storage"), 1);
});

test("取得失敗不留著，下一次重試", async () => {
  failNext = true;
  await assert.rejects(myMounts());
  const mounts = await myMounts();
  assert.equal(mounts.length, 1);
  assert.equal(count("/api/mounts"), 2);
});

test("清掉之後，進行中的舊請求失敗也不會刪掉新的", async () => {
  failNext = true;
  const old = myMounts();
  forgetDisks();
  const fresh = myMounts();
  await assert.rejects(old);
  await fresh;
  await myMounts();
  assert.equal(count("/api/mounts"), 2);
});
