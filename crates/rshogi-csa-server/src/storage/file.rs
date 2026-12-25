//! `KifuStorage` のローカルファイル実装。
//!
//! - `<topdir>/YYYY/MM/DD/<game_id>.csa` に CSA V2 棋譜を書き込む。
//!   日付は `game_id` 先頭の 8 桁が `YYYYMMDD` 形式である前提だが、形式が
//!   合わなければ `start_time` から推定する代わりにフォールバックの `unknown/`
//!   ディレクトリへ落とす（現状は緩く扱う方針）。
//! - 00LIST は `<topdir>/00LIST` にスペース区切り 1 行として追記する。
//! - 書き込みは原子的: まず一時ファイルに書いてから `rename` で確定する
//!   （中断してもファイルが半端な状態にならないようにするため）。
//!
//! `tokio-transport` フィーチャ下でのみコンパイルされる（`tokio::fs` が必要なため）。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::fs;
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;

use crate::error::StorageError;
use crate::port::{GameSummaryEntry, KifuStorage};
use crate::types::{GameId, StorageKey};

/// ローカルディレクトリへ CSA V2 棋譜と 00LIST を書き出す `KifuStorage`。
///
/// `append_summary` は同一インスタンス内で `Mutex` で直列化される。
/// 同一 `topdir` を別インスタンスから複数プロセスで叩くケースは想定外
/// （TCP サーバーは 1 プロセス・1 ストレージインスタンス）。
/// 空の対局 ID やパス区切り・コロン・制御文字を含む ID は形式エラーとして拒否する。
#[derive(Debug, Clone)]
pub struct FileKifuStorage {
    topdir: PathBuf,
    /// 00LIST 追記の同一プロセス直列化ロック（複数行の write が交錯しないため）。
    append_lock: Arc<Mutex<()>>,
}

impl FileKifuStorage {
    /// 指定ディレクトリ配下に書き込む新規ストレージを作る。
    ///
    /// `topdir` が存在しなくても OK（書き込み時に再帰生成する）。
    pub fn new<P: Into<PathBuf>>(topdir: P) -> Self {
        Self {
            topdir: topdir.into(),
            append_lock: Arc::new(Mutex::new(())),
        }
    }

    /// 棋譜ファイルの相対パス（`YYYY/MM/DD/<game_id>.csa`）を組み立てる。
    ///
    /// 先頭 8 文字を `chrono::NaiveDate` で厳密に YYYYMMDD として検証し、
    /// 不正日付（例 `20261340...`）や数字以外を含むものは `unknown/` に落とす。
    fn relative_kifu_path(&self, game_id: &GameId) -> Result<PathBuf, StorageError> {
        let id = game_id.as_str();
        // FORK の対局 ID はクライアント入力なので、OS にかかわらず単一のファイル名に限定する。
        if id.is_empty() || id.chars().any(|c| matches!(c, '/' | '\\' | ':') || c.is_control()) {
            return Err(StorageError::Malformed("invalid kifu game_id".to_owned()));
        }
        if let Some(head) = id.get(..8)
            && head.bytes().all(|b| b.is_ascii_digit())
            && chrono::NaiveDate::parse_from_str(head, "%Y%m%d").is_ok()
        {
            let yyyy = &head[0..4];
            let mm = &head[4..6];
            let dd = &head[6..8];
            return Ok(PathBuf::from(yyyy).join(mm).join(dd).join(format!("{id}.csa")));
        }
        Ok(PathBuf::from("unknown").join(format!("{id}.csa")))
    }

    fn zerozero_list_path(&self) -> PathBuf {
        self.topdir.join("00LIST")
    }
}

impl KifuStorage for FileKifuStorage {
    async fn save(&self, game_id: &GameId, csa_v2_text: &str) -> Result<StorageKey, StorageError> {
        let rel = self.relative_kifu_path(game_id)?;
        let abs = self.topdir.join(&rel);
        let parent =
            abs.parent().ok_or_else(|| StorageError::Io(format!("no parent for {abs:?}")))?;
        fs::create_dir_all(parent)
            .await
            .map_err(|e| StorageError::Io(format!("create_dir_all {parent:?}: {e}")))?;
        atomic_write(&abs, csa_v2_text.as_bytes()).await?;
        // StorageKey は呼び出し側が次のロード時に再現できる相対パス文字列にする。
        Ok(StorageKey::new(rel.to_string_lossy().into_owned()))
    }

    async fn load(&self, game_id: &GameId) -> Result<Option<String>, StorageError> {
        let rel = self.relative_kifu_path(game_id)?;
        let abs = self.topdir.join(&rel);
        match fs::read_to_string(&abs).await {
            Ok(body) => Ok(Some(body)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(StorageError::Io(format!("read {abs:?}: {e}"))),
        }
    }

    async fn append_summary(&self, entry: &GameSummaryEntry) -> Result<(), StorageError> {
        // 同一 FileKifuStorage インスタンスからの append を直列化する。
        // `tokio::fs::File::write_all` は内部で複数 write を呼び得るため、
        // 同時呼び出しがあると POSIX O_APPEND だけでは行内交錯を防げない。
        // 1 プロセス前提で Mutex 1 つの直列化で十分。複数プロセスから同一
        // ディレクトリを叩く運用が出てきたら flock(2) を併用する想定。
        let _guard = self.append_lock.lock().await;
        let path = self.zerozero_list_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .await
                .map_err(|e| StorageError::Io(format!("create_dir_all {parent:?}: {e}")))?;
        }
        let line = format!(
            "{} {} {} {} {} {}\n",
            entry.game_id,
            entry.sente,
            entry.gote,
            entry.start_time,
            entry.end_time,
            entry.result_code,
        );
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .await
            .map_err(|e| StorageError::Io(format!("open {path:?}: {e}")))?;
        f.write_all(line.as_bytes())
            .await
            .map_err(|e| StorageError::Io(format!("write {path:?}: {e}")))?;
        f.flush().await.map_err(|e| StorageError::Io(format!("flush {path:?}: {e}")))
    }
}

/// 原子的書き込み: 一時ファイルに書いた後 `rename` で目的のパスに置き換える。
async fn atomic_write(target: &Path, contents: &[u8]) -> Result<(), StorageError> {
    let tmp_path = tmp_sibling(target);
    {
        let mut f = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp_path)
            .await
            .map_err(|e| StorageError::Io(format!("create tmp {tmp_path:?}: {e}")))?;
        f.write_all(contents)
            .await
            .map_err(|e| StorageError::Io(format!("write tmp {tmp_path:?}: {e}")))?;
        f.sync_all()
            .await
            .map_err(|e| StorageError::Io(format!("sync tmp {tmp_path:?}: {e}")))?;
    }
    fs::rename(&tmp_path, target)
        .await
        .map_err(|e| StorageError::Io(format!("rename {tmp_path:?} -> {target:?}: {e}")))
}

/// 同じディレクトリ内で衝突しにくい一時ファイル名を作る。
fn tmp_sibling(target: &Path) -> PathBuf {
    let mut tmp = target.to_path_buf();
    let mut name = target.file_name().map(|s| s.to_owned()).unwrap_or_default();
    // PID とナノ秒タイムスタンプで一意化（POSIX 上で同一プロセス内の衝突は実質起きない）。
    let ts_ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    name.push(format!(".tmp.{pid}.{ts_ns}"));
    tmp.set_file_name(name);
    tmp
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::PlayerName;

    fn unique_topdir(tag: &str) -> PathBuf {
        let pid = std::process::id();
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("rshogi_csa_server_test_{tag}_{pid}_{ts}"))
    }

    #[tokio::test(flavor = "current_thread")]
    async fn save_writes_kifu_under_dated_directory() {
        let dir = unique_topdir("save_dated");
        let store = FileKifuStorage::new(&dir);
        let game_id = GameId::new("20260417120000");
        let key = store.save(&game_id, "V2.2\nN+alice\n").await.unwrap();
        // StorageKey は OS のパス区切りを含むため、PathBuf 比較で OS 非依存にする。
        assert_eq!(
            PathBuf::from(key.as_str()),
            PathBuf::from("2026").join("04").join("17").join("20260417120000.csa")
        );
        let abs = dir.join(key.as_str());
        let body = fs::read_to_string(&abs).await.unwrap();
        assert_eq!(body, "V2.2\nN+alice\n");
        // テストの後始末。
        let _ = fs::remove_dir_all(&dir).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn load_returns_saved_kifu_text() {
        let dir = unique_topdir("load_saved");
        let store = FileKifuStorage::new(&dir);
        let game_id = GameId::new("20260417120000");
        store.save(&game_id, "V2.2\nN+alice\n").await.unwrap();
        let body = store.load(&game_id).await.unwrap();
        assert_eq!(body.as_deref(), Some("V2.2\nN+alice\n"));
        store.save(&game_id, "second\n").await.unwrap();
        assert_eq!(store.load(&game_id).await.unwrap().as_deref(), Some("second\n"));
        let _ = fs::remove_dir_all(&dir).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn save_and_load_reject_path_components_before_io() {
        let dir = unique_topdir("invalid_id");
        let store = FileKifuStorage::new(&dir);
        for id in [
            "",
            "../outside",
            "20260417/../../../../outside",
            "..\\outside",
            "/outside",
            "C:outside",
            "game:stream",
            "game\0id",
            "game\nid",
        ] {
            let game_id = GameId::new(id);
            assert!(
                matches!(store.load(&game_id).await, Err(StorageError::Malformed(_))),
                "{id:?}"
            );
            assert!(
                matches!(store.save(&game_id, "V2.2\n").await, Err(StorageError::Malformed(_))),
                "{id:?}"
            );
        }
        assert!(!dir.exists());
    }

    /// ロックの待ち行列は先着順なので、待っている `append_summary` があれば、外側のロックを
    /// 離した直後の `try_lock` は失敗する。
    #[tokio::test(flavor = "current_thread")]
    async fn append_summary_waits_for_append_lock_and_keeps_existing_lines() {
        let dir = unique_topdir("lock_held");
        let store = FileKifuStorage::new(&dir);
        let entry = GameSummaryEntry {
            game_id: GameId::new("g1"),
            sente: PlayerName::new("alice"),
            gote: PlayerName::new("bob"),
            start_time: "2026-04-17T12:00:00Z".to_owned(),
            end_time: "2026-04-17T12:10:00Z".to_owned(),
            result_code: "#RESIGN".to_owned(),
        };
        let outer_guard = store.append_lock.lock().await;
        let mut append = std::pin::pin!(store.append_summary(&entry));
        let pending = std::future::poll_fn(|cx| {
            std::task::Poll::Ready(append.as_mut().poll(cx).is_pending())
        })
        .await;
        assert!(pending);
        drop(outer_guard);
        assert!(store.append_lock.try_lock().is_err());
        append.await.unwrap();
        let second = GameSummaryEntry {
            game_id: GameId::new("g2"),
            ..entry.clone()
        };
        store.append_summary(&second).await.unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("00LIST")).await.unwrap(),
            "g1 alice bob 2026-04-17T12:00:00Z 2026-04-17T12:10:00Z #RESIGN\n\
             g2 alice bob 2026-04-17T12:00:00Z 2026-04-17T12:10:00Z #RESIGN\n"
        );
        let _ = fs::remove_dir_all(&dir).await;
    }
}
