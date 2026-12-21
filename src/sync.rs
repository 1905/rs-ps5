use crate::{
    SignedOut, Store, atomic,
    gallery::{self, Forbidden, Gallery},
    media,
    store::{id, usable},
    try_lock,
};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashSet},
    fs, io,
};

#[derive(Default, Debug)]
pub struct Report {
    pub fresh: usize,
    pub total: usize,
    pub failed: Vec<(String, String)>,
    pub repaired: usize,
    pub skipped: usize,
    pub unconverted: usize,
    pub busy: bool,
}
impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.busy {
            return write!(f, "Sync already running in background");
        }
        write!(f, "Synced {} new, {} total", self.fresh, self.total)?;
        if self.repaired > 0 {
            write!(f, ", {} repaired", self.repaired)?;
        }
        if self.skipped > 0 {
            write!(f, ", {} skipped", self.skipped)?;
        }
        if self.unconverted > 0 {
            write!(f, ", {} waiting for conversion", self.unconverted)?;
        }
        if !self.failed.is_empty() {
            write!(f, ", {} failed", self.failed.len())?;
        }
        Ok(())
    }
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Failure {
    attempts: u64,
    last_error: String,
    #[serde(serialize_with = "crate::iso_seconds")]
    failed_at: DateTime<Utc>,
    permanent: bool,
}
impl Store {
    pub fn sync(&self, force: bool, progress: impl FnMut(String)) -> Result<Report> {
        self.check_cancelled()?;
        self.session(false)?
            .filter(|s| s.active())
            .ok_or(SignedOut)?;
        self.sync_from(
            &gallery::Psn {
                store: self,
                http: gallery::client()?,
            },
            force,
            progress,
        )
    }
    fn sync_from(
        &self,
        source: &impl Gallery,
        force: bool,
        mut progress: impl FnMut(String),
    ) -> Result<Report> {
        let Some(_lock) = try_lock(&self.root.join(".sync.lock"))? else {
            return Ok(Report {
                busy: true,
                ..Report::default()
            });
        };
        let mut records = self.load()?;
        let mut report = Report {
            repaired: self.reconcile(&mut records, &mut progress)?,
            ..Report::default()
        };
        let failures_path = self.root.join("failures.json");
        let mut failures: BTreeMap<String, Failure> = match fs::read(&failures_path) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(data) => data,
                Err(_) => {
                    let backup = self.root.join(format!(
                        "failures.json.corrupt-{}",
                        Utc::now().format("%s%f")
                    ));
                    fs::rename(&failures_path, &backup)?;
                    eprintln!("Moved damaged retry history to {}", backup.display());
                    BTreeMap::new()
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e.into()),
        };
        let mut known: HashSet<String> = records
            .iter()
            .filter(|r| self.file(r).is_some())
            .filter_map(|r| id(&r["item"]).map(str::to_owned))
            .collect();
        let mut cursors = HashSet::new();
        let mut cursor = None;
        for _ in 0..1000 {
            self.check_cancelled()?;
            let mut page = source.page(cursor.as_deref())?;
            if page.items.is_empty() {
                break;
            }
            for item in std::mem::take(&mut page.items) {
                self.check_cancelled()?;
                let Some(key) = id(&item) else { continue };
                if !known.insert(key.to_owned()) {
                    continue;
                }
                if !force
                    && failures.get(key).is_some_and(|f| {
                        f.permanent || Utc::now() - f.failed_at < Duration::hours(24)
                    })
                {
                    report.skipped += 1;
                    continue;
                }
                let title = item["sceTitleName"]
                    .as_str()
                    .or_else(|| item["title"].as_str())
                    .unwrap_or("capture");
                progress(format!("Downloading {title}…"));
                self.check_cancelled()?;
                let mut result = source.download(&page, &item);
                if matches!(&result, Err(e) if e.is::<Forbidden>()) {
                    self.check_cancelled()?;
                    page = source.page(cursor.as_deref())?;
                    result = source.download(&page, &item);
                }
                match result {
                    Ok(path) => {
                        ensure!(
                            path.parent() == Some(&self.media) && usable(&path),
                            "Download produced no usable file"
                        );
                        let name = path
                            .file_name()
                            .unwrap()
                            .to_str()
                            .context("Unsupported media filename")?;
                        let record = json!({"item":item,"fileName":name});
                        if let Some(old) = records.iter_mut().find(|r| id(&r["item"]) == Some(key))
                        {
                            old["fileName"] = name.into();
                            old["item"]
                                .as_object_mut()
                                .unwrap()
                                .extend(item.as_object().unwrap().clone());
                        } else {
                            records.push(record)
                        }
                        self.save(&records)?;
                        report.fresh += 1;
                        if failures.remove(key).is_none() {
                            continue;
                        }
                    }
                    Err(e) => {
                        self.check_cancelled()?;
                        if e.is::<SignedOut>()
                            || e.is::<io::Error>()
                            || e.downcast_ref::<reqwest::Error>()
                                .is_some_and(|e| !e.is_status() && !e.is_decode())
                        {
                            return Err(e);
                        }
                        let last_error = format!("{e:#}");
                        report.failed.push((title.to_owned(), last_error.clone()));
                        let attempts = failures
                            .get(key)
                            .map_or(1, |f| f.attempts.saturating_add(1));
                        failures.insert(
                            key.into(),
                            Failure {
                                attempts,
                                last_error,
                                failed_at: Utc::now(),
                                permanent: e.is::<media::Permanent>(),
                            },
                        );
                    }
                }
                atomic(&failures_path, &serde_json::to_vec_pretty(&failures)?)?;
            }
            cursor = page
                .next
                .filter(|s| !s.is_empty() && s != "-1" && cursors.insert(s.clone()));
            if cursor.is_none() {
                break;
            }
        }
        for record in &records {
            let Some(path) = self.file(record) else {
                continue;
            };
            report.total += 1;
            if crate::store::is_video(&record["item"]) && media::pending(&path) {
                report.unconverted += 1;
            }
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gallery::Page;
    use std::{cell::Cell, path::PathBuf};
    struct Fake<'a>(&'a Store, Cell<usize>);
    impl Gallery for Fake<'_> {
        fn page(&self, _: Option<&str>) -> Result<Page> {
            let mut page = Page::default();
            page.items = vec![json!({"id":"abc"}), json!({"id":"retry"})];
            page.next = Some("same".into());
            Ok(page)
        }
        fn download(&self, _: &Page, item: &serde_json::Value) -> Result<PathBuf> {
            self.1.set(self.1.get() + 1);
            if self.1.get() == 1 {
                return Err(Forbidden.into());
            }
            if item["id"] == "retry" && self.1.get() == 3 {
                return Err(media::Permanent("unsupported".into()).into());
            }
            let p = self.0.media.join(format!("{}.jpg", id(item).unwrap()));
            fs::write(&p, b"media")?;
            Ok(p)
        }
    }
    #[test]
    fn cancelled_sync_stops_before_transfer_and_does_not_back_off() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path().into()).unwrap();
        let fake = Fake(&store, Cell::new(0));
        let ui = store.clone();
        let result = store.sync_from(&fake, false, |_| ui.cancel_sync());
        assert!(result.unwrap_err().to_string().contains("cancelled"));
        assert_eq!(fake.1.get(), 0);
        assert!(!store.root.join("failures.json").exists());
        store.sign_out().unwrap();
        assert!(store.sync_cancelled());
        store.resume_sync();
        assert!(store.check_cancelled().is_ok());
    }

    #[test]
    fn lock_pagination_cookie_retry_and_backoff() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path().into()).unwrap();
        let fake = Fake(&store, Cell::new(0));
        let sync = |force| store.sync_from(&fake, force, |_| {}).unwrap();
        let guard = try_lock(&store.root.join(".sync.lock")).unwrap().unwrap();
        assert!(sync(false).busy);
        drop(guard);
        fs::write(store.root.join("failures.json"), "{broken").unwrap();
        let first = sync(false);
        let history: serde_json::Value =
            serde_json::from_slice(&fs::read(store.root.join("failures.json")).unwrap()).unwrap();
        assert_eq!(history["retry"]["failedAt"].as_str().unwrap().len(), 20);
        assert!(fs::read_dir(&store.root).unwrap().flatten().any(|f| {
            f.file_name()
                .to_string_lossy()
                .starts_with("failures.json.corrupt-")
        }));
        assert_eq!((first.fresh, first.failed.len(), fake.1.get()), (1, 1, 3));
        assert_eq!(sync(false).skipped, 1);
        assert_eq!(sync(true).total, 2);
        assert_eq!(sync(false).fresh, 0);
    }
}
