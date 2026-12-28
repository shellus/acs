use crate::{
    codex,
    config::{text, Mode},
    storage::{read, write, Store},
};
use anyhow::{bail, Context, Result};
use rusqlite::{backup::Backup, Connection, OpenFlags};
use serde::Serialize;
use serde_json::Value;
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

const ACCOUNT_KEYS: [&str; 3] = ["account_scoped", "creator_user_id", "creator_account_id"];
const CREATOR_COLUMNS: [&str; 2] = ["creator_user_id", "creator_account_id"];

#[derive(Clone, Serialize)]
pub struct Progress {
    pub phase: String,
    pub completed: usize,
    pub total: usize,
}
#[derive(Serialize)]
pub struct Report {
    pub changed: usize,
    pub backup: Option<PathBuf>,
    pub provider: &'static str,
}
struct Rollout {
    path: PathBuf,
    original: tempfile::NamedTempFile,
    updated: tempfile::NamedTempFile,
    modified: filetime::FileTime,
}
struct TablePlan {
    count_sql: String,
    update_sql: String,
}
fn report(progress: &impl Fn(Progress), phase: &str, completed: usize, total: usize) {
    progress(Progress {
        phase: phase.into(),
        completed,
        total,
    });
}

/// 根据当前磁盘上的 `config.toml` 解析 Codex 生效模式的 provider ID（官方模式 `openai`，自定义模式 `custom`）。
pub fn target_provider(store: &Store) -> Result<&'static str> {
    let bytes = read(&store.roots.codex.join("config.toml"))?;
    let doc = codex::parse_doc(text(&bytes)?)?;
    Ok(match codex::mode(&doc) {
        Mode::Official => "openai",
        Mode::Custom => "custom",
    })
}

/// 解除本地历史会话与创建账号的绑定（`account_scoped`、`creator_user_id`、`creator_account_id`），不改写 `model_provider` 且不生成全量备份。
pub fn unbind_accounts(store: &Store) -> Result<usize> {
    let _lock = store.lock()?;
    unbind_accounts_locked(&store.roots.codex)
}

/// 在调用方已持有 `Store::lock` 时增量解除 Codex 历史会话的账号归属。
pub(crate) fn unbind_accounts_locked(codex_root: &Path) -> Result<usize> {
    sync_locked(codex_root, None, false, |_| {}).map(|(changed, _)| changed)
}

/// 显式修复本地历史对话：先备份，再将 `model_provider` 对齐为当前生效模式并解除账号归属绑定。
pub fn repair(store: &Store, progress: impl Fn(Progress)) -> Result<Report> {
    let _lock = store.lock()?;
    let provider = target_provider(store)?;
    let (changed, backup) = sync_locked(&store.roots.codex, Some(provider), true, progress)?;
    Ok(Report {
        changed,
        backup,
        provider,
    })
}

fn sync_locked(
    codex_root: &Path,
    target_provider: Option<&'static str>,
    create_backup: bool,
    progress: impl Fn(Progress),
) -> Result<(usize, Option<PathBuf>)> {
    let mut paths = Vec::new();
    for name in ["sessions", "archived_sessions"] {
        let root = codex_root.join(name);
        if !root.exists() {
            continue;
        }
        for entry in walkdir::WalkDir::new(root).follow_links(false) {
            let entry = entry?;
            if entry.file_type().is_file() && entry.path().extension().is_some_and(|x| x == "jsonl")
            {
                paths.push(entry.into_path());
            }
        }
    }
    paths.sort();
    let mut rollouts = Vec::new();
    report(&progress, "扫描对话", 0, paths.len());
    for (i, path) in paths.iter().enumerate() {
        if let Some(change) = prepare_rollout(path, target_provider)? {
            rollouts.push(change);
        }
        report(&progress, "扫描对话", i + 1, paths.len());
    }
    let databases = databases(codex_root, target_provider)?;
    if rollouts.is_empty() && databases.is_empty() {
        report(&progress, "修复对话", 0, 0);
        return Ok((0, None));
    }
    let mut connection = Connection::open_in_memory()?;
    connection.busy_timeout(Duration::from_secs(3))?;
    // A single transaction spans attached databases; SQL errors roll all databases back.
    for (i, path) in databases.iter().enumerate() {
        connection.execute(
            &format!("ATTACH DATABASE ?1 AS db{i}"),
            [path.to_string_lossy().as_ref()],
        )?;
    }
    let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let mut plans = Vec::new();
    let mut rows = 0;
    for i in 0..databases.len() {
        for table in ["threads", "local_thread_catalog"] {
            let columns = table_columns(&tx, &format!("db{i}"), table)?;
            if let Some(plan) = plan_table(&columns, &format!("db{i}.{table}"), target_provider) {
                rows += tx.query_row(&plan.count_sql, [], |r| r.get::<_, usize>(0))?;
                plans.push(plan);
            }
        }
        report(&progress, "统计数据库", i + 1, databases.len());
    }
    let total = rows + rollouts.len();
    if total == 0 {
        tx.rollback()?;
        report(&progress, "修复对话", 0, 0);
        return Ok((0, None));
    }
    let backup = if create_backup {
        let dir = codex_root
            .join("backups_state/provider-sync")
            .join(uuid::Uuid::new_v4().simple().to_string());
        fs::create_dir_all(&dir)?;
        let backup_total = rollouts.len() + databases.len();
        let mut completed = 0;
        for rollout in &rollouts {
            let destination = dir.join(rollout.path.strip_prefix(codex_root)?);
            fs::create_dir_all(destination.parent().unwrap())?;
            fs::copy(rollout.original.path(), destination)?;
            completed += 1;
            report(&progress, "备份对话", completed, backup_total);
        }
        for path in &databases {
            let destination = dir.join(path.strip_prefix(codex_root)?);
            fs::create_dir_all(destination.parent().unwrap())?;
            let source = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let mut dest = Connection::open(destination)?;
            Backup::new(&source, &mut dest)?.run_to_completion(
                128,
                Duration::from_millis(10),
                None,
            )?;
            completed += 1;
            report(&progress, "备份对话", completed, backup_total);
        }
        if let Some(config) = read(&codex_root.join("config.toml"))? {
            write(&dir.join("config.toml"), Some(&config))?;
        }
        write(
            &dir.join("manifest.json"),
            Some(&serde_json::to_vec_pretty(&serde_json::json!({
                "provider": target_provider,
                "unbind_accounts": true,
                "rollouts": rollouts
                    .iter()
                    .map(|r| r.path.strip_prefix(codex_root).unwrap())
                    .collect::<Vec<_>>(),
                "databases": databases
                    .iter()
                    .map(|p| p.strip_prefix(codex_root).unwrap())
                    .collect::<Vec<_>>(),
            }))?),
        )?;
        Some(dir)
    } else {
        None
    };
    let mut applied = Vec::new();
    let operation = (|| -> Result<()> {
        let mut done = 0;
        report(&progress, "修复对话", 0, total);
        // Execute every SQL update before touching rollout files or committing.
        for plan in &plans {
            done += tx.execute(&plan.update_sql, [])?;
            report(&progress, "修复对话", done, total);
        }
        for (i, rollout) in rollouts.iter().enumerate() {
            if !files_equal(&rollout.path, rollout.original.path())? {
                bail!("修复期间对话发生变化：{}", rollout.path.display())
            }
            replace_from_file(&rollout.path, rollout.updated.path(), rollout.modified)?;
            applied.push(i);
            done += 1;
            report(&progress, "修复对话", done, total);
        }
        tx.commit()?;
        Ok(())
    })();
    if let Err(error) = operation {
        let mut failures = Vec::new();
        for i in applied.into_iter().rev() {
            let rollout = &rollouts[i];
            let restore = (|| -> Result<()> {
                if !files_equal(&rollout.path, rollout.updated.path())? {
                    bail!("{} 再次变化，未覆盖外部修改", rollout.path.display())
                }
                replace_from_file(&rollout.path, rollout.original.path(), rollout.modified)
            })();
            if let Err(e) = restore {
                failures.push(e.to_string());
            }
        }
        let rollback = if failures.is_empty() {
            "无".into()
        } else {
            failures.join("；")
        };
        match backup {
            Some(dir) => bail!(
                "对话修复失败：{error:#}。备份：{}。回滚错误：{rollback}",
                dir.display()
            ),
            None => bail!("解除历史对话账号绑定失败：{error:#}。回滚错误：{rollback}"),
        }
    }
    Ok((total, backup))
}

fn rewrite_line(
    line: &str,
    index: usize,
    target_provider: Option<&'static str>,
) -> Result<Option<String>> {
    // 非首行的巨型事件记录（含截图或长输出）绝大部分不是 session_meta，先做轻量过滤避免全量反序列化。
    if index > 0 && !line.contains("session_meta") && !line.contains("\\u") && !line.contains("\\U")
    {
        return Ok(None);
    }
    let trimmed = line.trim_start_matches('\u{feff}');
    let Ok(mut record) = serde_json::from_str::<Value>(trimmed) else {
        return Ok(None);
    };
    if record.get("type").and_then(Value::as_str) != Some("session_meta") {
        return Ok(None);
    }
    let Some(payload) = record.get_mut("payload").and_then(Value::as_object_mut) else {
        return Ok(None);
    };
    let mut changed = false;
    for key in ACCOUNT_KEYS {
        if payload.remove(key).is_some() {
            changed = true;
        }
    }
    if let Some(provider) = target_provider {
        if payload.get("model_provider").and_then(Value::as_str) != Some(provider) {
            payload.insert("model_provider".into(), Value::String(provider.into()));
            changed = true;
        }
    }
    if !changed {
        return Ok(None);
    }
    let ending = if line.ends_with("\r\n") {
        "\r\n"
    } else if line.ends_with('\n') {
        "\n"
    } else {
        ""
    };
    let bom = if line.starts_with('\u{feff}') {
        "\u{feff}"
    } else {
        ""
    };
    Ok(Some(format!(
        "{bom}{}{ending}",
        serde_json::to_string(&record)?
    )))
}

fn rollout_has_changes(path: &Path, target_provider: Option<&'static str>) -> Result<bool> {
    let mut reader = BufReader::new(File::open(path)?);
    let mut line = String::new();
    let mut index = 0;
    while reader.read_line(&mut line)? > 0 {
        if rewrite_line(&line, index, target_provider)?.is_some() {
            return Ok(true);
        }
        line.clear();
        index += 1;
    }
    Ok(false)
}

fn prepare_rollout(path: &Path, target_provider: Option<&'static str>) -> Result<Option<Rollout>> {
    if !rollout_has_changes(path, target_provider)? {
        return Ok(None);
    }
    let original = tempfile::NamedTempFile::new()?;
    let updated = tempfile::NamedTempFile::new()?;
    let file = File::open(path)?;
    let modified = filetime::FileTime::from_last_modification_time(&file.metadata()?);
    let mut reader = BufReader::new(file);
    let mut orig_writer = BufWriter::new(original);
    let mut upd_writer = BufWriter::new(updated);
    let mut line = String::new();
    let mut index = 0;
    let mut changed = false;
    while reader.read_line(&mut line)? > 0 {
        orig_writer.write_all(line.as_bytes())?;
        if let Some(rewritten) = rewrite_line(&line, index, target_provider)? {
            upd_writer.write_all(rewritten.as_bytes())?;
            changed = true;
        } else {
            upd_writer.write_all(line.as_bytes())?;
        }
        line.clear();
        index += 1;
    }
    let original = orig_writer.into_inner().map_err(|e| e.into_error())?;
    let updated = upd_writer.into_inner().map_err(|e| e.into_error())?;
    if changed {
        Ok(Some(Rollout {
            path: path.into(),
            original,
            updated,
            modified,
        }))
    } else {
        Ok(None)
    }
}

fn files_equal(a: &Path, b: &Path) -> Result<bool> {
    let file_a = match File::open(a) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e).with_context(|| format!("读取 {}", a.display())),
    };
    let file_b = File::open(b).with_context(|| format!("读取 {}", b.display()))?;
    if file_a.metadata()?.len() != file_b.metadata()?.len() {
        return Ok(false);
    }
    let mut reader_a = BufReader::with_capacity(64 * 1024, file_a);
    let mut reader_b = BufReader::with_capacity(64 * 1024, file_b);
    let mut buf_a = [0u8; 8192];
    let mut buf_b = [0u8; 8192];
    loop {
        let n = reader_a.read(&mut buf_a)?;
        if n == 0 {
            return Ok(true);
        }
        reader_b.read_exact(&mut buf_b[..n])?;
        if buf_a[..n] != buf_b[..n] {
            return Ok(false);
        }
    }
}

fn replace_from_file(
    destination: &Path,
    source: &Path,
    modified: filetime::FileTime,
) -> Result<()> {
    let parent = destination.parent().context("无父目录")?;
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    if let Ok(meta) = fs::metadata(destination) {
        tmp.as_file().set_permissions(meta.permissions())?;
    }
    let mut reader = File::open(source).with_context(|| format!("读取 {}", source.display()))?;
    io::copy(&mut reader, tmp.as_file_mut())?;
    tmp.as_file().sync_all()?;
    tmp.persist(destination)
        .map_err(|e| e.error)
        .with_context(|| format!("替换 {}", destination.display()))?;
    filetime::set_file_mtime(destination, modified)?;
    Ok(())
}

fn databases(root: &Path, target_provider: Option<&'static str>) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for directory in [root.to_path_buf(), root.join("sqlite")] {
        if !directory.exists() {
            continue;
        }
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            let p = entry.path();
            if !entry.file_type()?.is_file() {
                continue;
            }
            let name = p.file_name().unwrap().to_string_lossy();
            let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
            if (directory == root && name.starts_with("state_") && ext == "sqlite")
                || (directory != root && ["db", "sqlite", "sqlite3"].contains(&ext))
            {
                let connection = Connection::open_with_flags(&p, OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .with_context(|| format!("读取数据库 {}", p.display()))?;
                let mut matched = false;
                for table in ["threads", "local_thread_catalog"] {
                    let columns = table_columns(&connection, "main", table)?;
                    if plan_table(&columns, table, target_provider).is_some() {
                        matched = true;
                        break;
                    }
                }
                if matched {
                    paths.push(p);
                }
            }
        }
    }
    paths.sort();
    if paths.len() > 10 {
        bail!("数据库超过 SQLite 单事务附加上限，未修改历史")
    }
    Ok(paths)
}

fn table_columns(connection: &Connection, schema: &str, table: &str) -> Result<Vec<String>> {
    connection
        .prepare(&format!("PRAGMA {schema}.table_info({table})"))?
        .query_map([], |r| r.get(1))?
        .collect::<rusqlite::Result<_>>()
        .map_err(Into::into)
}

fn plan_table(
    columns: &[String],
    qualified_name: &str,
    target_provider: Option<&'static str>,
) -> Option<TablePlan> {
    let mut assignments = Vec::new();
    let mut predicates = Vec::new();
    if let Some(provider) = target_provider {
        if columns.iter().any(|column| column == "model_provider") {
            assignments.push(format!("model_provider = '{provider}'"));
            predicates.push(format!("model_provider IS NOT '{provider}'"));
        }
    }
    for column in CREATOR_COLUMNS {
        if columns.iter().any(|c| c == column) {
            assignments.push(format!("{column} = NULL"));
            predicates.push(format!("{column} IS NOT NULL"));
        }
    }
    if assignments.is_empty() {
        return None;
    }
    let where_clause = predicates.join(" OR ");
    Some(TablePlan {
        count_sql: format!("SELECT COUNT(*) FROM {qualified_name} WHERE {where_clause}"),
        update_sql: format!(
            "UPDATE {qualified_name} SET {} WHERE {where_clause}",
            assignments.join(", ")
        ),
    })
}
