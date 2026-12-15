//! 跨硬碟的複製與移動，在背景一批一批進行。一批是接下來幾秒內複製完的項目（至少一個）：
//! 每個項目各等一次硬碟的話，勾選幾千個小檔案就要等幾千次；一批只要等兩次。
//!
//! 每一批：
//! 1. 複製到目的地硬碟的 `.manorcloud/tmp/transfer-{編號}/`，等複本全部寫進硬碟
//! 2. 放到目的地資料夾（同名時自動加上編號），再等改名寫進硬碟
//! 3. 複製：記下這一批完成。移動：先記下「這幾個已經放好」，刪除來源，再記下完成。
//!    來源在複製期間被改變（大小不同）的項目保留來源，並說明原因
//!
//! 中斷都是安全的：重新啟動時，已經完成的項目跳過；放好但還沒刪除來源的項目只刪除來源；
//! 還沒放好的那一批丟掉暫存，重新複製。取消之後，已經完成的項目留在目的地。

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use sqlx::SqlitePool;

use crate::{
    db::transfers::{self as transfers_db, Transfer},
    space::{self, Space, SpaceKey},
    storage,
    tree::{self, OnConflict, RelPath},
};

/// 進度多久寫進資料庫一次
const PROGRESS_INTERVAL: Duration = Duration::from_millis(500);

/// 一批最多複製多久，之後等硬碟、記下完成。越長等硬碟的次數越少，
/// 但中斷時要重新複製的也越多
const BATCH_TIME: Duration = Duration::from_secs(5);

/// 在背景執行一筆傳輸
pub fn spawn(pool: SqlitePool, data_dir: Arc<Path>, id: i64) {
    tokio::spawn(async move {
        if let Err(e) = run(&pool, &data_dir, id).await {
            eprintln!("transfer {id}: failed: {e}");
            if let Err(db) = transfers_db::finish(&pool, id, "failed", Some(&e)).await {
                eprintln!("transfer {id}: cannot record the failure: {db}");
            }
        }
    });
}

/// 伺服器啟動時，接著做完上次沒有做完的傳輸
pub async fn resume_all(pool: &SqlitePool, data_dir: &Arc<Path>) {
    match transfers_db::running(pool).await {
        Ok(ids) => {
            for id in ids {
                println!("transfer {id}: resuming");
                spawn(pool.clone(), Arc::clone(data_dir), id);
            }
        }
        Err(e) => eprintln!("cannot read the unfinished transfers: {e}"),
    }
}

/// 兩個空間，以及來源、目的地資料夾（建立時與每次執行時都用它再檢查一次權限）
pub struct Plan {
    pub from: Space,
    pub to: Space,
    pub from_dir: RelPath,
    pub to_dir: RelPath,
}

/// 找出兩個空間並確認權限：目的地可以寫入；移動時，每個來源項目都可以刪除；
/// 而且不能放進自己裡面（兩個空間在同一顆硬碟時才可能發生）
pub async fn plan(
    pool: &SqlitePool,
    data_dir: &Path,
    user_id: i64,
    admin: bool,
    t: &TransferSpec<'_>,
) -> Result<Plan, PlanError> {
    let key = |text: &str| SpaceKey::parse(Some(text)).ok_or(PlanError::NotFound);
    let from = space::resolve(pool, data_dir, user_id, admin, key(t.from_space)?).await?;
    let to = space::resolve(pool, data_dir, user_id, admin, key(t.to_space)?).await?;
    let path =
        |text: &str| RelPath::parse(text).map_err(|_| PlanError::Invalid("Invalid path".into()));
    let (from_dir, to_dir) = (path(t.from_dir)?, path(t.to_dir)?);

    to.check_write_in(&to_dir).map_err(PlanError::Denied)?;
    let same_disk = from.root == to.root;
    for name in t.names {
        let item = from_dir.child(name);
        if t.kind == "move" {
            from.check_modify(&item).map_err(PlanError::Denied)?;
        }
        if same_disk && to.abs(&to_dir)?.starts_with(&from.abs(&item)?) {
            return Err(PlanError::Invalid(
                "A folder can't be copied or moved into itself".into(),
            ));
        }
    }
    Ok(Plan {
        from,
        to,
        from_dir,
        to_dir,
    })
}

/// 一筆傳輸要做什麼
pub struct TransferSpec<'a> {
    pub kind: &'a str,
    pub from_space: &'a str,
    pub from_dir: &'a str,
    pub names: &'a [String],
    pub to_space: &'a str,
    pub to_dir: &'a str,
}

#[derive(Debug)]
pub enum PlanError {
    NotFound,
    Invalid(String),
    Denied(String),
    Space(space::SpaceError),
}

impl From<space::OutOfReach> for PlanError {
    fn from(_: space::OutOfReach) -> Self {
        PlanError::NotFound
    }
}

impl From<space::SpaceError> for PlanError {
    fn from(e: space::SpaceError) -> Self {
        PlanError::Space(e)
    }
}

impl PlanError {
    fn message(&self) -> String {
        match self {
            PlanError::NotFound => "the folder is no longer available to you".to_string(),
            PlanError::Invalid(m) | PlanError::Denied(m) => m.clone(),
            PlanError::Space(space::SpaceError::Unavailable(m)) => m.clone(),
            PlanError::Space(e) => format!("{e:?}"),
        }
    }
}

async fn run(pool: &SqlitePool, data_dir: &Path, id: i64) -> Result<(), String> {
    let Some(t) = transfers_db::find(pool, id).await.map_err(db_error)? else {
        return Ok(());
    };
    if t.state != "running" {
        return Ok(());
    }
    let role: Option<String> = sqlx::query_scalar("SELECT role FROM users WHERE id = ?")
        .bind(t.owner_id)
        .fetch_optional(pool)
        .await
        .map_err(db_error)?;
    let names: Vec<String> = serde_json::from_str(&t.names).map_err(|e| e.to_string())?;
    let spec = TransferSpec {
        kind: &t.kind,
        from_space: &t.from_space,
        from_dir: &t.from_dir,
        names: &names,
        to_space: &t.to_space,
        to_dir: &t.to_dir,
    };
    let plan = plan(
        pool,
        data_dir,
        t.owner_id,
        role.as_deref() == Some("admin"),
        &spec,
    )
    .await
    .map_err(|e| e.message())?;

    let mut done = Done {
        items: usize::try_from(t.done_items).unwrap_or(0),
        bytes: t.done_bytes,
        skipped: serde_json::from_str(&t.skipped).unwrap_or_default(),
    };

    // 重新啟動：上次已經放到目的地（也寫進硬碟了）的項目，只剩刪除來源
    let placed = usize::try_from(t.placed_items)
        .unwrap_or(0)
        .min(names.len().saturating_sub(done.items));
    if placed > 0 {
        for name in &names[done.items..done.items + placed] {
            if t.kind != "move" {
                break;
            }
            if let Ok(Some(source)) = resolve_source(&plan, name).await {
                remove_quietly(source).await;
            }
        }
        if !transfers_db::finish_items(pool, id, placed as i64, done.bytes, &done.skipped)
            .await
            .map_err(db_error)?
        {
            return Ok(());
        }
        done.items += placed;
    }

    let staging = storage::tmp_dir(&plan.to.root).join(format!("transfer-{id}"));
    remove_quietly(staging.clone()).await;
    let finished = match open_staging(&staging).await {
        Ok(sync) => {
            let job = Job {
                pool,
                id,
                plan: &plan,
                moving: t.kind == "move",
                staging: &staging,
                sync,
            };
            transfer_items(&job, &names, &mut done).await
        }
        Err(e) => Err(e),
    };
    remove_quietly(staging).await;
    if !finished? {
        return Ok(());
    }
    transfers_db::finish(pool, id, "done", None)
        .await
        .map_err(db_error)?;
    println!("transfer {id}: done");
    Ok(())
}

/// 執行中的一筆傳輸
struct Job<'a> {
    pool: &'a SqlitePool,
    id: i64,
    plan: &'a Plan,
    moving: bool,
    /// 目的地硬碟上的暫存資料夾
    staging: &'a Path,
    /// 開始寫入之前開啟的目的地檔案系統：用它等寫進硬碟
    sync: Arc<storage::FsSync>,
}

/// 已經完成的部分，與資料庫中的紀錄一致
struct Done {
    /// 項目數：names 的前幾個
    items: usize,
    bytes: i64,
    /// 略過的項目與原因
    skipped: Vec<String>,
}

/// 複製到暫存的一批
struct Batch {
    items: Vec<Staged>,
    /// 下一個項目無法複製的原因：先放好、記下這一批，再回報
    error: Option<String>,
}

/// 複製到暫存的一個項目
struct Staged {
    name: String,
    /// 暫存資料夾中的複本
    staged: PathBuf,
    /// 來源。None：已經不存在，沒有東西要放
    source: Option<PathBuf>,
    /// 開始複製前來源的大小（移動時用來確認來源沒有改變）
    source_size: u64,
    /// 複製的位元組數
    bytes: i64,
    /// 略過的部分與原因
    skipped: Vec<String>,
    /// 移動：放好之後刪除來源（來源在複製期間改變時保留）
    delete_source: bool,
}

/// 建立暫存資料夾，並在開始寫入之前開啟它所在的檔案系統：
/// 之後寫進這顆硬碟失敗的話，等硬碟時才回報得到
async fn open_staging(staging: &Path) -> Result<Arc<storage::FsSync>, String> {
    let staging = staging.to_path_buf();
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&staging)?;
        storage::FsSync::open(&staging)
    })
    .await
    .map_err(|e| e.to_string())?
    .map(Arc::new)
    .map_err(|e| format!("cannot use the destination disk: {e}"))
}

/// 一批一批處理還沒完成的項目。回傳 Ok(false)：被取消
async fn transfer_items(job: &Job<'_>, names: &[String], done: &mut Done) -> Result<bool, String> {
    while done.items < names.len() {
        // 1. 複製接下來的一批到暫存，一邊回報進度
        let Some(batch) = copy_batch(job, names, done).await? else {
            return Ok(false);
        };
        // 2. 寫進硬碟、放到目的地、記下完成（移動時刪除來源）
        if !commit_batch(job, batch.items, done).await? {
            return Ok(false);
        }
        if let Some(e) = batch.error {
            return Err(e);
        }
    }
    Ok(true)
}

/// 把還沒完成的項目一個一個複製到暫存，複製了 BATCH_TIME 就停（至少一個項目），一邊回報進度。
/// 被取消時回傳 None
async fn copy_batch(job: &Job<'_>, names: &[String], done: &Done) -> Result<Option<Batch>, String> {
    let (first, done_bytes) = (done.items, done.bytes);
    let progress = Arc::new(tree::Progress::default());
    let copying = async {
        let started = Instant::now();
        let mut batch = Batch {
            items: Vec::new(),
            error: None,
        };
        for (index, name) in names.iter().enumerate().skip(first) {
            if !batch.items.is_empty() && started.elapsed() >= BATCH_TIME {
                break;
            }
            // 暫存用編號命名：不分大小寫的硬碟（例如 exFAT）上，只差大小寫的名稱不會撞在一起
            let staged = job.staging.join(index.to_string());
            match copy_item(job, name, staged, &progress).await {
                Ok(item) => batch.items.push(item),
                Err(e) => {
                    batch.error = Some(e);
                    break;
                }
            }
            if progress.stop.load(Ordering::Relaxed) {
                break;
            }
        }
        batch
    };
    tokio::pin!(copying);
    let batch = loop {
        tokio::select! {
            batch = &mut copying => break batch,
            () = tokio::time::sleep(PROGRESS_INTERVAL) => {
                let copied = i64::try_from(progress.copied.load(Ordering::Relaxed)).unwrap_or(0);
                let alive = transfers_db::set_progress(job.pool, job.id, done_bytes + copied).await;
                // 被取消或資料庫出錯：背景的複製在下一個區塊停下來
                if !matches!(alive, Ok(true)) {
                    progress.stop.store(true, Ordering::Relaxed);
                }
                alive.map_err(db_error)?;
            }
        }
    };
    if progress.stop.load(Ordering::Relaxed) || !still_running(job.pool, job.id).await? {
        return Ok(None);
    }
    Ok(Some(batch))
}

/// 把一個項目複製到暫存資料夾中的 `staged`
async fn copy_item(
    job: &Job<'_>,
    name: &str,
    staged: PathBuf,
    progress: &Arc<tree::Progress>,
) -> Result<Staged, String> {
    let mut item = Staged {
        name: name.to_string(),
        staged,
        source: None,
        source_size: 0,
        bytes: 0,
        skipped: Vec::new(),
        delete_source: false,
    };
    let Some(source) = resolve_source(job.plan, name).await? else {
        item.skipped.push(format!("{name}: it no longer exists"));
        return Ok(item);
    };
    let before = progress.copied.load(Ordering::Relaxed);
    let size = tokio::task::spawn_blocking({
        let (progress, source) = (Arc::clone(progress), source.clone());
        let (staging, target) = (job.staging.to_path_buf(), item.staged.clone());
        move || -> io::Result<u64> {
            let size = tree::tree_size(&source);
            if size > storage::available_bytes(&staging)? {
                return Err(io::Error::new(
                    io::ErrorKind::StorageFull,
                    "not enough space",
                ));
            }
            tree::copy_tracked(&source, &target, &progress)?;
            Ok(size)
        }
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| match e.kind() {
        io::ErrorKind::StorageFull => {
            "there isn't enough free space on the destination".to_string()
        }
        _ => format!("cannot copy {name}: {e}"),
    })?;
    item.bytes = i64::try_from(progress.copied.load(Ordering::Relaxed) - before).unwrap_or(0);
    item.skipped = progress
        .skipped
        .lock()
        .map(|mut paths| std::mem::take(&mut *paths))
        .unwrap_or_default()
        .into_iter()
        .map(|path| format!("{path}: not a regular file or folder (for example a link)"))
        .collect();
    item.source = Some(source);
    item.source_size = size;
    Ok(item)
}

/// 把複製到暫存的一批寫進硬碟、放到目的地並記下完成；移動時刪除來源。回傳 Ok(false)：被取消
async fn commit_batch(
    job: &Job<'_>,
    mut items: Vec<Staged>,
    done: &mut Done,
) -> Result<bool, String> {
    if items.is_empty() {
        return Ok(true);
    }
    // 1. 等複本全部寫進硬碟，才放到目的地
    sync_disk(&job.sync).await?;

    // 2. 移動：來源在複製期間改變（大小不同）的項目保留來源
    if job.moving {
        items = tokio::task::spawn_blocking(move || {
            for item in &mut items {
                let Some(source) = &item.source else {
                    continue;
                };
                item.delete_source = tree::tree_size(source) == item.source_size;
                if !item.delete_source {
                    let message = format!(
                        "{}: it changed while being moved, so the original was kept",
                        item.name
                    );
                    item.skipped.push(message);
                }
            }
            items
        })
        .await
        .map_err(|e| e.to_string())?;
    }

    // 3. 放到目的地（同名時自動加上編號）
    if !still_running(job.pool, job.id).await? {
        return Ok(false);
    }
    let dest = job
        .plan
        .to
        .abs(&job.plan.to_dir)
        .map_err(|_| "Item not found".to_string())?;
    let to_root = job.plan.to.root.clone();
    let staged: Vec<Option<(PathBuf, String)>> = items
        .iter()
        .map(|item| {
            item.source
                .as_ref()
                .map(|_| (item.staged.clone(), item.name.clone()))
        })
        .collect();
    let (placed, failure) =
        tokio::task::spawn_blocking(move || place_all(&to_root, &dest, &staged))
            .await
            .map_err(|e| e.to_string())?;

    // 4. 等改名寫進硬碟，才記下完成、刪除來源
    if let Err(e) = sync_disk(&job.sync).await {
        // 放好的複本不一定完整寫進去了：收回（改名放上去的，不會蓋掉別的項目），來源沒有動過
        for path in placed {
            remove_quietly(path).await;
        }
        return Err(e);
    }

    // 5. 記下完成。移動時，連續要刪除來源的項目一起先記下「已經放好」，再刪除來源
    let ready = failure.as_ref().map_or(items.len(), |(index, _)| *index);
    let mut rest = &items[..ready];
    while let Some(first) = rest.first() {
        let delete = first.delete_source;
        let len = rest
            .iter()
            .take_while(|item| item.delete_source == delete)
            .count();
        let (group, tail) = rest.split_at(len);
        rest = tail;
        let bytes = done.bytes + group.iter().map(|item| item.bytes).sum::<i64>();
        let mut skipped = done.skipped.clone();
        skipped.extend(group.iter().flat_map(|item| item.skipped.iter().cloned()));
        let count = len as i64;
        if delete {
            if !transfers_db::set_placed(job.pool, job.id, count, bytes, &skipped)
                .await
                .map_err(db_error)?
            {
                return Ok(false);
            }
            for source in group.iter().filter_map(|item| item.source.clone()) {
                remove_quietly(source).await;
            }
        }
        if !transfers_db::finish_items(job.pool, job.id, count, bytes, &skipped)
            .await
            .map_err(db_error)?
        {
            return Ok(false);
        }
        *done = Done {
            items: done.items + len,
            bytes,
            skipped,
        };
    }

    // 6. 放不上去的項目
    match failure {
        None => Ok(true),
        Some((_, e)) if e.kind() == io::ErrorKind::NotFound => {
            Err("the destination folder no longer exists".to_string())
        }
        Some((index, e)) => Err(format!("cannot put {} in place: {e}", items[index].name)),
    }
}

/// 依序把暫存的複本放到目的地資料夾中的名稱（None：沒有東西要放），遇到第一個放不上去的就停。
/// 回傳放好的路徑，以及放不上去的那個項目的位置與原因
fn place_all(
    to_root: &Path,
    dest: &RelPath,
    items: &[Option<(PathBuf, String)>],
) -> (Vec<PathBuf>, Option<(usize, io::Error)>) {
    let dir = match tree::resolve_dir(to_root, dest) {
        Ok(dir) => dir,
        Err(e) => return (Vec::new(), Some((0, e))),
    };
    let mut placed = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let Some((staged, name)) = item else {
            continue;
        };
        match tree::place(staged, &dir, name, OnConflict::Rename) {
            Ok(actual) => placed.push(dir.join(actual)),
            Err(e) => return (placed, Some((index, e))),
        }
    }
    (placed, None)
}

/// 等目的地硬碟的寫入全部完成（在背景執行緒等，不卡住其他工作）
async fn sync_disk(sync: &Arc<storage::FsSync>) -> Result<(), String> {
    let sync = Arc::clone(sync);
    tokio::task::spawn_blocking(move || sync.sync())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("cannot write to the destination disk: {e}"))
}

/// 來源項目在硬碟上的路徑。已經不存在時回傳 None
async fn resolve_source(plan: &Plan, name: &str) -> Result<Option<PathBuf>, String> {
    let rel = plan
        .from
        .abs(&plan.from_dir.child(name))
        .map_err(|_| "Item not found".to_string())?;
    let root = plan.from.root.clone();
    match tokio::task::spawn_blocking(move || tree::resolve(&root, &rel, true))
        .await
        .map_err(|e| e.to_string())?
    {
        Ok(source) => Ok(Some(source)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot open {name}: {e}")),
    }
}

fn db_error(e: sqlx::Error) -> String {
    format!("database error: {e}")
}

async fn still_running(pool: &SqlitePool, id: i64) -> Result<bool, String> {
    Ok(transfers_db::find(pool, id)
        .await
        .map_err(db_error)?
        .is_some_and(|t: Transfer| t.state == "running"))
}

async fn remove_quietly(path: PathBuf) {
    let result = tokio::task::spawn_blocking(move || match tree::remove_path(&path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            Err(format!("cannot remove {}: {e}", path.display()))
        }
        _ => Ok(()),
    })
    .await;
    if let Ok(Err(e)) = result {
        eprintln!("transfer: {e}");
    }
}
