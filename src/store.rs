use crate::{atomic, media, try_lock};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Local, Utc};
use serde_json::Value;
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::SystemTime,
};

pub fn home() -> Result<PathBuf> {
    Ok(PathBuf::from(env::var_os("HOME").context("HOME is unset")?))
}

#[derive(Clone)]
pub struct Store {
    pub root: PathBuf,
    pub media: PathBuf,
    cancelled: Arc<AtomicBool>,
}

#[derive(Clone, Debug)]
pub struct Capture {
    pub id: String,
    pub item: Value,
    pub path: PathBuf,
    pub date: Option<DateTime<Local>>,
    pub modified: SystemTime,
}

pub(crate) fn number(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str()?.parse().ok())
        .or_else(|| value.as_f64().map(|f| f as i64))
}

pub(crate) fn is_video(item: &Value) -> bool {
    number(&item["ugcType"]) == Some(2)
}

pub(crate) fn id(item: &Value) -> Option<&str> {
    item["id"].as_str().filter(|s| {
        !s.is_empty()
            && *s != "."
            && *s != ".."
            && !s.contains(['/', '\\'])
            && !s.chars().any(char::is_control)
    })
}

impl Capture {
    pub fn video(&self) -> bool {
        is_video(&self.item)
    }
    pub fn kind(&self) -> &'static str {
        if self.video() { "video" } else { "screenshot" }
    }
    pub fn field(&self, key: &str) -> Option<&str> {
        self.item[key].as_str()
    }
    pub fn file_size(&self) -> Option<i64> {
        number(&self.item["fileSize"])
    }
    pub fn title(&self) -> &str {
        self.field("sceTitleName")
            .or_else(|| self.field("title"))
            .unwrap_or("Unknown game")
    }
    pub fn matches(&self, query: &str) -> bool {
        let q = query.trim().to_lowercase();
        self.title().to_lowercase().contains(&q)
            || self
                .field("title")
                .unwrap_or_default()
                .to_lowercase()
                .contains(&q)
    }
    pub fn ensure_file(&self) -> Result<()> {
        ensure!(
            usable(&self.path),
            "Missing or empty file {}",
            self.path.display()
        );
        Ok(())
    }
    pub fn copy_to(&self, dir: &Path, friendly: bool) -> Result<PathBuf> {
        self.ensure_file()?;
        let ext = self
            .path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or(if self.video() { "mp4" } else { "jpg" });
        let name = if friendly {
            let game = self.field("sceTitleName").unwrap_or("Unknown").replace(
                |ch: char| "/\\:*?\"<>|".contains(ch) || ch.is_control(),
                " ",
            );
            let stamp = self
                .date
                .map(|d| d.format("%Y-%m-%d at %H.%M.%S").to_string())
                .unwrap_or_else(|| self.id.clone());
            let kind = if self.video() { "Clip" } else { "Screenshot" };
            format!("{} {kind} {stamp}.{ext}", game.trim())
        } else {
            self.path.file_name().unwrap().to_string_lossy().to_string()
        };
        copy_unique(&self.path, dir, &name, friendly)
    }
}

pub fn open(path: &Path, reveal: bool) -> Result<()> {
    let mut cmd = Command::new(if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else {
        "xdg-open"
    });
    if reveal && cfg!(target_os = "macos") {
        cmd.arg("-R");
    }
    let path = if reveal && !cfg!(target_os = "macos") {
        path.parent().unwrap_or(path)
    } else {
        path
    };
    ensure!(
        cmd.arg(path).status()?.success(),
        "Could not open {}",
        path.display()
    );
    Ok(())
}

pub fn copy_unique(src: &Path, dir: &Path, name: &str, friendly: bool) -> Result<PathBuf> {
    ensure!(safe_name(name), "Invalid file name");
    fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    let mut source = fs::File::open(src)?;
    io::copy(&mut source, &mut temp)?;
    temp.as_file()
        .set_permissions(source.metadata()?.permissions())?;
    temp.as_file().sync_all()?;
    let stem = Path::new(name).file_stem().unwrap().to_string_lossy();
    let ext = &name[stem.len()..];
    for n in 1.. {
        let next = match (n, friendly) {
            (1, _) => name.to_owned(),
            (_, true) => format!("{stem} ({n}){ext}"),
            _ => format!("{stem} {n}{ext}"),
        };
        let target = dir.join(next);
        match temp.persist_noclobber(&target) {
            Ok(_) => return Ok(target),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => temp = e.file,
            Err(e) => return Err(e.error.into()),
        }
    }
    unreachable!()
}

pub(crate) fn usable(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() > 0)
}
fn safe_name(s: &str) -> bool {
    !s.is_empty() && s != "." && s != ".." && !s.contains(['/', '\0'])
}

fn scratch_name(name: &str) -> bool {
    let Some((stem, ext)) = name.strip_prefix('.').and_then(|s| s.rsplit_once('.')) else {
        return false;
    };
    let Some((_, operation)) = stem.rsplit_once('.') else {
        return false;
    };
    let token = match ext {
        "mp4" => operation
            .strip_prefix("remux-")
            .or_else(|| operation.strip_prefix("download-")),
        "ts" | "part" => operation.strip_prefix("download-"),
        _ => None,
    };
    token.is_some_and(|s| {
        // tempfile's six random characters, or the Swift app's UUID.
        (s.len() == 6 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
            || (s.len() == 36
                && s.bytes().enumerate().all(|(i, b)| {
                    if matches!(i, 8 | 13 | 18 | 23) {
                        b == b'-'
                    } else {
                        b.is_ascii_hexdigit()
                    }
                }))
    })
}

impl Store {
    pub fn resolve() -> Result<Self> {
        let root = match env::var_os("PS5CAPTURES_ROOT").filter(|p| !p.is_empty()) {
            Some(p) => PathBuf::from(p),
            None => home()?.join("Library/Application Support/PS5Captures"),
        };
        Self::at(root)
    }
    pub fn at(root: PathBuf) -> Result<Self> {
        let root = std::path::absolute(root)?;
        let media = root.join("media");
        fs::create_dir_all(&media).with_context(|| format!("Cannot create {}", media.display()))?;
        Ok(Self {
            root,
            media,
            cancelled: Arc::default(),
        })
    }
    pub fn cancel_sync(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
    pub fn sync_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
    pub(crate) fn check_cancelled(&self) -> Result<()> {
        ensure!(!self.sync_cancelled(), "Sync cancelled");
        Ok(())
    }
    /// Reset only after the cancelled operation has returned.
    pub fn resume_sync(&self) {
        self.cancelled.store(false, Ordering::Release);
    }
    // A kill or watchdog exit skips Drop. Only touch stale work files while
    // holding .sync.lock, and leave all visible files and symlinks alone.
    fn cleanup_scratch(&self) -> Result<()> {
        for entry in fs::read_dir(&self.media)? {
            let path = entry?.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if scratch_name(name)
                && let Ok(meta) = path.symlink_metadata()
                && meta.is_file()
                && meta
                    .modified()?
                    .elapsed()
                    .is_ok_and(|age| age.as_secs() > 3600)
            {
                let _ = fs::remove_file(path);
            }
        }
        Ok(())
    }
    pub fn meta(&self) -> PathBuf {
        self.root.join("meta.json")
    }
    pub(crate) fn load(&self) -> Result<Vec<Value>> {
        let data = match fs::read(self.meta()) {
            Ok(data) => data,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(e).context("Cannot read meta.json"),
        };
        match serde_json::from_slice(&data) {
            Ok(list) => Ok(list),
            Err(e) => {
                let stamp = fs::metadata(self.meta())?
                    .modified()?
                    .duration_since(SystemTime::UNIX_EPOCH)?
                    .as_nanos();
                let backup = self.root.join(format!("meta.json.corrupt-{stamp}"));
                if !backup.exists() {
                    atomic(&backup, &data)?;
                }
                bail!(
                    "Unreadable meta.json ({e}). Saved {}. Repair it before syncing.",
                    backup.display()
                )
            }
        }
    }
    pub(crate) fn save(&self, records: &[Value]) -> Result<()> {
        atomic(&self.meta(), &serde_json::to_vec(records)?)
    }
    pub(crate) fn file(&self, record: &Value) -> Option<PathBuf> {
        let name = record["fileName"].as_str().filter(|s| safe_name(s))?;
        let path = self.media.join(name);
        usable(&path).then_some(path)
    }
    fn names(&self) -> Result<Vec<PathBuf>> {
        let mut files = vec![];
        for entry in fs::read_dir(&self.media)? {
            let path = entry?.path();
            if !path.file_name().unwrap().to_string_lossy().starts_with('.') && usable(&path) {
                files.push(path);
            }
        }
        Ok(files)
    }
    fn candidate(files: &[PathBuf], item: &Value, repair: bool) -> Option<PathBuf> {
        let key = id(item)?;
        let exts: &[&str] = match (is_video(item), repair) {
            (true, true) => &["mp4", "m4v", "mov", "ts", "m2ts", "mts"],
            (true, false) => &["mp4", "m4v", "mov"],
            _ => &["jpg", "jpeg", "png", "heic", "webp"],
        };
        files
            .iter()
            .filter_map(|p| {
                let stem = p.file_stem()?.to_str()?;
                let prefix = stem.strip_suffix(key)?;
                if !prefix.is_empty() && !prefix.ends_with(['_', '-', ' ']) {
                    return None;
                }
                let ext = p.extension()?.to_str()?;
                Some((exts.iter().position(|v| v.eq_ignore_ascii_case(ext))?, p))
            })
            .min()
            .map(|(_, p)| p.clone())
    }
    pub fn captures(&self) -> Result<Vec<Capture>> {
        let mut files = None;
        let mut entries = vec![];
        for record in self.load()? {
            let item = &record["item"];
            let Some(key) = id(item) else { continue };
            let path = if let Some(p) = self.file(&record) {
                p
            } else {
                if files.is_none() {
                    files = Some(self.names()?);
                }
                let Some(p) = Self::candidate(files.as_ref().unwrap(), item, false) else {
                    continue;
                };
                p
            };
            let Ok(modified) = path.metadata().and_then(|m| m.modified()) else {
                continue;
            };
            let date = item["uploadDate"].as_str().and_then(|raw| {
                DateTime::parse_from_rfc3339(raw)
                    .or_else(|_| DateTime::parse_from_rfc3339(&format!("{raw}Z")))
                    .ok()
                    .map(|d| d.with_timezone(&Local))
            });
            entries.push(Capture {
                id: key.to_owned(),
                item: item.clone(),
                path,
                date,
                modified,
            });
        }
        entries.sort_by(|a, b| (b.date, &b.id).cmp(&(a.date, &a.id)));
        Ok(entries)
    }
    pub fn repair(&self, mut progress: impl FnMut(String)) -> Result<usize> {
        let Some(_guard) = try_lock(&self.root.join(".sync.lock"))? else {
            return Ok(0);
        };
        self.reconcile(&mut self.load()?, &mut progress)
    }
    pub(crate) fn reconcile(
        &self,
        records: &mut [Value],
        progress: &mut impl FnMut(String),
    ) -> Result<usize> {
        self.cleanup_scratch()?;
        let files = self.names()?;
        let mut count = 0;
        let mut converted = vec![];
        for record in records.iter_mut() {
            if self.sync_cancelled() {
                break;
            }
            let item = &record["item"];
            let Some(key) = id(item) else { continue };
            let mut path = self
                .file(record)
                .or_else(|| Self::candidate(&files, item, true));
            if let Some(src) = &path
                && is_video(item)
                && media::pending(src)
            {
                progress(format!(
                    "Converting {}…",
                    item["sceTitleName"].as_str().unwrap_or("clip")
                ));
                if self.sync_cancelled() {
                    break;
                }
                let discontinuous = media::discontinuous(src);
                let mut dest = if discontinuous
                    || src
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
                {
                    src.with_extension("").with_extension("mp4")
                } else {
                    src.with_extension("mp4")
                };
                // A user may already have a different file under the same stem.
                if dest.try_exists()? {
                    dest = self
                        .media
                        .join(format!("converted-{}-{key}.mp4", Utc::now().format("%s%f")));
                }
                match media::remux(src, &dest, discontinuous) {
                    Ok(()) => {
                        converted.push(src.clone());
                        path = Some(dest);
                    }
                    Err(e) => eprintln!("Conversion failed for {key}, kept original ({e:#})"),
                }
            }
            let name = path
                .as_deref()
                .and_then(Path::file_name)
                .and_then(|s| s.to_str());
            if name != record["fileName"].as_str() {
                if count == 0 {
                    let backup = self.root.join(format!(
                        "meta.json.before-repair-{}",
                        Utc::now().format("%Y%m%dT%H%M%S%.9fZ")
                    ));
                    atomic(&backup, &fs::read(self.meta())?)?;
                }
                record["fileName"] = name.into();
                count += 1;
            }
        }
        if count > 0 {
            self.save(records)?;
        }
        // Only archive a source once its replacement is durable and nothing still references it.
        for src in converted {
            if records.iter().any(|r| self.file(r).as_ref() == Some(&src)) {
                continue;
            }
            let dir = self.root.join("originals");
            let result = fs::create_dir_all(&dir).and_then(|_| {
                let mut target = dir.join(src.file_name().unwrap());
                if target.exists() {
                    target = dir.join(format!(
                        "{}-{}",
                        Utc::now().format("%s%f"),
                        src.file_name().unwrap().to_string_lossy()
                    ));
                }
                fs::hard_link(&src, target)?;
                fs::remove_file(&src)
            });
            if let Err(e) = result {
                eprintln!("Kept {} in place ({e})", src.display());
            }
        }
        // Even on cancellation, finish recording conversions already completed.
        self.check_cancelled()?;
        Ok(count)
    }
}
