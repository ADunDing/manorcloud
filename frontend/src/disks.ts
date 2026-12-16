// 硬碟清單的暫存：管理員的 /api/admin/storage、一般使用者的 /api/mounts。
//
// 每切換一次資料夾，側欄的硬碟捷徑、路徑的第一段（硬碟名稱）與複製、移動的目的地都需要這份清單。
// 以前各自向伺服器要一次，打開硬碟時同一份清單要抓三次。硬碟的設定很少改變：
// 同時發出的請求共用同一次，取得的結果重複使用一分鐘。
//
// 什麼時候重新取得：
// - 這個分頁裡任何管理操作（/api/admin/ 的修改）成功之後：新增、移除硬碟、改掛載、搬移使用者等
// - 資料夾打不開時（硬碟可能剛被移除，或掛載被收回），以及登出時（下一個登入的人不能看到上一個人的）
// - 超過一分鐘：其他分頁、其他裝置做的修改，最晚一分鐘後出現
//
// 儲存位置與使用者管理的頁面顯示容量和搬移進度，必須是最新的：那些頁面直接向伺服器取得，不經過這裡。

import { api, onModified } from "./api.js";
import type { Mount, StorageOverview } from "./types.js";

/** 取得的結果重複使用多久 */
const CACHE_MS = 60_000;

interface Entry {
  readonly promise: Promise<unknown>;
  /** 送出請求的時間 */
  readonly at: number;
}

/** 網址 → 最近一次的請求（進行中或已經完成） */
const entries = new Map<string, Entry>();

/** 管理員：所有硬碟與每個使用者的檔案在哪一顆 */
export function storageOverview(): Promise<StorageOverview> {
  return cached<StorageOverview>("/api/admin/storage");
}

/** 一般使用者：管理員掛載給他的硬碟 */
export function myMounts(): Promise<readonly Mount[]> {
  return cached<readonly Mount[]>("/api/mounts");
}

/** 清掉暫存：下一次一定向伺服器重新取得 */
export function forgetDisks(): void {
  entries.clear();
}

// 管理操作可能改了硬碟清單。這只會清掉這個分頁的暫存；其他分頁等一分鐘後過期
onModified((path) => {
  if (path.startsWith("/api/admin/")) {
    forgetDisks();
  }
});

/**
 * 同一個網址的結果：一分鐘內重複使用，同時的請求共用同一次。
 * 回傳的物件由所有呼叫端共用，不能修改（型別都是 readonly）
 */
function cached<T>(url: string): Promise<T> {
  const now = Date.now();
  const entry = entries.get(url);
  // 時間倒退（電腦的時鐘被調整）時 age 是負的：當成過期，不要一直用舊的
  const age = entry === undefined ? -1 : now - entry.at;
  if (entry !== undefined && age >= 0 && age < CACHE_MS) {
    return entry.promise as Promise<T>;
  }
  const promise = api.get<T>(url);
  const fresh: Entry = { promise, at: now };
  entries.set(url, fresh);
  // 失敗的結果不留著，下一次重試。等待期間被清掉、換成了新的請求時，不動新的
  promise.catch(() => {
    if (entries.get(url) === fresh) {
      entries.delete(url);
    }
  });
  return promise;
}
