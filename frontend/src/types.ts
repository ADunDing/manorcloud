// API 回應的型別。
//
// 注意：這些型別是「我們相信伺服器會回傳這個形狀」，TypeScript 不會在執行時檢查。
// 欄位名稱必須與 Rust 端的回應型別保持一致。

/** 使用者角色，對應 users.role 的 CHECK 約束 */
export type Role = "admin" | "member";

/**
 * 登入、GET /api/me、POST /api/me/credentials 的回應。
 * 對應 Rust 端 web/auth.rs 的 UserResponse。
 */
export interface User {
  readonly id: number;
  readonly username: string;
  readonly role: Role;
  /** 密碼是臨時的：必須先顯示修改畫面，其他 API 都會回 403 */
  readonly must_change_password: boolean;
  /** 管理員要求開啟兩步驟驗證，而這個帳號還沒有設定：必須先完成設定 */
  readonly two_factor_setup_required: boolean;
}

/**
 * 列表中的一個檔案或資料夾（由 ApiItem 轉換而來，見 listing.ts）。
 * id 只是在這一次列表中的順序：列表與選取用它辨認項目；實際操作一律用名稱組成路徑。
 * 時間是 Unix 秒數。
 */
export interface FileItem {
  readonly id: number;
  readonly parent_id: number | null;
  readonly name: string;
  readonly kind: "file" | "folder";
  /** 資料夾為 null */
  readonly size: number | null;
  readonly mime: string | null;
  readonly created_at: number;
  readonly updated_at: number;
}

/** 資料夾中的一個項目（GET /api/files 的 items）。名稱就是硬碟上的檔名 */
export interface ApiItem {
  readonly name: string;
  readonly kind: "file" | "folder";
  /** 資料夾為 null */
  readonly size: number | null;
  /** 修改時間（Unix 秒數） */
  readonly modified: number;
  /** 不能改名、搬移或刪除（硬碟最上層的 users） */
  readonly locked: boolean;
}

/** GET /api/files */
export interface Listing {
  /** 這個資料夾不能修改時的原因；可以修改時是 null */
  readonly read_only: string | null;
  /** false：分享給成員的硬碟沒有垃圾桶，刪除就是永久刪除 */
  readonly trash: boolean;
  readonly items: readonly ApiItem[];
}

/** GET /api/config 的回應：前端需要知道的伺服器設定 */
export interface ServerConfig {
  /** 單一檔案的上傳上限（位元組） */
  readonly max_upload_bytes: number;
  /** 上傳的分段大小（位元組）；null：自動，依網速調整 */
  readonly upload_chunk_bytes: number | null;
}

/** 垃圾桶中的一個項目（GET /api/trash） */
export interface TrashItem {
  readonly id: number;
  readonly name: string;
  readonly kind: "file" | "folder";
  /** 檔案的大小；資料夾是裡面所有檔案的總和 */
  readonly size: number;
  /** 放進垃圾桶的時間（Unix 秒數） */
  readonly trashed_at: number;
  /** 原本的位置，由上往下的資料夾名稱；空的代表 My files */
  readonly location: readonly string[];
}

/** GET /api/storage 的回應：檔案所在硬碟的容量（位元組）。對應 Rust 端 web/spaces.rs 的 StorageResponse */
export interface StorageInfo {
  readonly total_bytes: number;
  readonly available_bytes: number;
}

/** 使用者管理頁的一列。對應 Rust 端 web/admin.rs 的 UserItem */
export interface ManagedUser {
  readonly id: number;
  readonly username: string;
  readonly role: Role;
  readonly disabled: boolean;
  readonly must_change_password: boolean;
  /** SQLite 的 CURRENT_TIMESTAMP 文字（UTC），例如 "2026-11-01 07:23:59" */
  readonly created_at: string;
}

/** 一個儲存位置。對應 Rust 端 web/storage.rs 的 VolumeItem */
export interface StorageVolume {
  /** null：資料目錄（Default） */
  readonly id: number | null;
  readonly name: string;
  readonly path: string;
  /** 硬碟沒有掛載、或讀不到容量時為 null */
  readonly total_bytes: number | null;
  readonly available_bytes: number | null;
  /** 有幾個使用者在這裡 */
  readonly users: number;
  /** 掛載給了幾個人 */
  readonly mounted: number;
  /** 用途：false 存放成員的個人檔案；true 分享給成員 */
  readonly shared: boolean;
}

/** 掛載給自己的儲存位置。對應 Rust 端 web/mounts.rs 的 MountItem */
export interface Mount {
  /** 儲存位置的編號：檔案的 API 用 space={id} */
  readonly id: number;
  readonly name: string;
  /** false：只能瀏覽與下載 */
  readonly writable: boolean;
}

/** 更換位置時的搬移進度 */
export interface StorageMove {
  readonly user_id: number;
  readonly target_volume_id: number | null;
  readonly total_bytes: number;
  readonly moved_bytes: number;
  /** 失敗的原因；null 代表進行中 */
  readonly error: string | null;
}

/** 每個使用者在哪個位置、哪個資料夾 */
interface StorageAssignment {
  readonly user_id: number;
  readonly username: string;
  /** null：資料目錄（Default） */
  readonly volume_id: number | null;
  /** 他在這個位置中的資料夾名稱（通常等於帳號名稱） */
  readonly folder: string;
}

/** GET /api/admin/storage */
export interface StorageOverview {
  /** 第一個是資料目錄 */
  readonly volumes: readonly StorageVolume[];
  readonly users: readonly StorageAssignment[];
  readonly moves: readonly StorageMove[];
}

/** POST /api/admin/users 的回應 */
export interface CreatedUser {
  readonly user: ManagedUser;
  /** 只在這次回應中出現一次 */
  readonly temporary_password: string;
}

/** POST /api/admin/users/{id}/reset-password 的回應 */
export interface ResetPasswordResponse {
  /** 只在這次回應中出現一次 */
  readonly temporary_password: string;
}

/**
 * 錯誤代碼。對應 Rust 端 web/error.rs 的 `AppError::code()` 與 `Forbidden::code()`。
 * 這些字串是前後端的約定，兩邊必須同步修改。
 */
export type ErrorCode =
  // 403 的細分原因
  | "cross_origin"
  | "account_disabled"
  | "password_change_required"
  | "wrong_current_password"
  | "admin_required"
  | "two_factor_setup_required"
  // 其他狀態碼的通用代碼
  | "bad_request"
  | "unauthorized"
  | "not_found"
  | "conflict"
  | "payload_too_large"
  | "internal"
  | "insufficient_storage"
  | "bad_gateway"
  | "unavailable"
  // 登入失敗次數過多，暫時鎖定（429）
  | "too_many_attempts"
  // 分段上傳（409）
  | "offset_mismatch"
  | "upload_busy"
  | "upload_damaged"
  | "upload_incomplete"
  | "name_conflict"
  | "too_many_uploads";
