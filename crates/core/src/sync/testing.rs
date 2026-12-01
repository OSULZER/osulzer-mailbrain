//! Shared test doubles for the sync tests.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use super::source::{MailSource, SyncError};
use crate::db::folders::FolderRole;
use crate::mail::model::{FolderState, PartInfo, RemoteFolder, RemoteHeader, SpecialUse};

#[derive(Clone)]
pub(crate) struct FakeMail {
    pub(crate) message_id: String,
    pub(crate) date: i64,
    pub(crate) flags: Vec<String>,
    pub(crate) parts: Vec<PartInfo>,
    pub(crate) bodies: HashMap<String, Vec<u8>>,
}

pub(crate) fn text_part(id: &str) -> PartInfo {
    PartInfo {
        part: id.into(),
        mime_type: "text/plain".into(),
        charset: Some("utf-8".into()),
        encoding: None,
        size: 10,
        filename: None,
        is_attachment: false,
        disposition: None,
    }
}

/// Mail number `n`: message id `<n@x>`, date `n * 100`, one text part.
pub(crate) fn mail(n: u32) -> FakeMail {
    FakeMail {
        message_id: format!("<{n}@x>"),
        date: i64::from(n) * 100,
        flags: vec![],
        parts: vec![text_part("1")],
        bodies: HashMap::from([("1".to_string(), format!("text {n}").into_bytes())]),
    }
}

pub(crate) struct FakeFolder {
    pub(crate) uidvalidity: u32,
    pub(crate) role: Option<FolderRole>,
    pub(crate) selectable: bool,
    /// Gmail special-use flag (`\All`, ...) the LIST entry carries.
    pub(crate) special: Option<SpecialUse>,
    pub(crate) mails: BTreeMap<u32, FakeMail>,
    /// Lower bound of the reported uidnext (UIDs are never reused).
    pub(crate) uidnext_floor: u32,
    /// HIGHESTMODSEQ reported by EXAMINE (`None`: no CONDSTORE).
    pub(crate) highestmodseq: Option<u64>,
}

impl FakeFolder {
    pub(crate) fn new(uids: impl IntoIterator<Item = u32>) -> Self {
        FakeFolder {
            uidvalidity: 1,
            role: None,
            selectable: true,
            special: None,
            uidnext_floor: 0,
            highestmodseq: None,
            mails: uids.into_iter().map(|u| (u, mail(u))).collect(),
        }
    }
}

#[derive(Default)]
pub(crate) struct FakeState {
    pub(crate) folders: HashMap<String, FakeFolder>,
    pub(crate) selected: Option<String>,
    pub(crate) calls: Vec<String>,
    /// Consumed by the next call of any method.
    pub(crate) fail_next: Option<SyncError>,
    /// Fails the `fetch_parts` call with this ordinal (0-based) once.
    pub(crate) fail_parts_at: Option<(usize, SyncError)>,
    pub(crate) parts_calls: usize,
    pub(crate) examines: usize,
    /// On the examine with this ordinal (0-based) the folder's uidvalidity changes.
    pub(crate) bump_uidvalidity_at: Option<(usize, u32)>,
    /// `fetch_parts` for this UID fails with a protocol error.
    pub(crate) fail_parts_for_uid: Option<u32>,
    /// Calls with this prefix (`examine`, `fetch_flags`, `fetch_headers`) fail with a protocol
    /// error while the folder is the target; `examine` only on the ordinals listed (all if
    /// empty).
    pub(crate) fail_in_folder: Option<(String, &'static str, Vec<usize>)>,
    /// Consumed by the next `fetch_flags` call, which fails with it.
    pub(crate) fail_flags_once: Option<SyncError>,
    /// The fake server is Gmail: `list_folders` applies `gmail_folder_rules`.
    pub(crate) gmail: bool,
}

impl FakeState {
    pub(crate) fn selected(&mut self) -> Result<&mut FakeFolder, SyncError> {
        let path = self
            .selected
            .clone()
            .ok_or_else(|| SyncError::Protocol("no folder".into()))?;
        Ok(self.folders.get_mut(&path).unwrap())
    }

    pub(crate) fn log(&mut self, call: String) -> Result<(), SyncError> {
        self.calls.push(call);
        self.fail_next.take().map_or(Ok(()), Err)
    }

    /// Protocol error if `fail_in_folder` matches the call in `path`.
    fn folder_failure(&self, path: &str, prefix: &str, ordinal: usize) -> Result<(), SyncError> {
        match &self.fail_in_folder {
            Some((p, m, at))
                if p == path
                    && *m == prefix
                    && (prefix != "examine" || at.is_empty() || at.contains(&ordinal)) =>
            {
                Err(SyncError::Protocol(format!("{prefix} in {path} kaputt")))
            }
            _ => Ok(()),
        }
    }

    fn selected_failure(&self, prefix: &str) -> Result<(), SyncError> {
        match self.selected.clone() {
            Some(path) => self.folder_failure(&path, prefix, 0),
            None => Ok(()),
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct FakeSource(pub(crate) Arc<Mutex<FakeState>>);

impl FakeSource {
    pub(crate) fn with(folders: Vec<(&str, FakeFolder)>) -> Self {
        let s = FakeSource::default();
        for (p, f) in folders {
            s.state().folders.insert(p.to_string(), f);
        }
        s
    }

    pub(crate) fn state(&self) -> std::sync::MutexGuard<'_, FakeState> {
        self.0.lock().unwrap()
    }

    pub(crate) fn calls(&self, prefix: &str) -> Vec<String> {
        self.state()
            .calls
            .iter()
            .filter(|c| c.starts_with(prefix))
            .cloned()
            .collect()
    }
}

#[async_trait::async_trait]
impl MailSource for FakeSource {
    async fn list_folders(&mut self) -> Result<Vec<RemoteFolder>, SyncError> {
        let mut st = self.state();
        st.log("list_folders".into())?;
        let mut v: Vec<RemoteFolder> = st
            .folders
            .iter()
            .map(|(p, f)| RemoteFolder {
                path: p.clone(),
                role: f.role,
                selectable: f.selectable,
                delimiter: Some('/'),
                role_by_name: false,
                skip_sync: false,
                sync_last: false,
                special: f.special,
            })
            .collect();
        v.sort_by(|a, b| a.path.cmp(&b.path));
        if st.gmail {
            super::imap_map::gmail_folder_rules(&mut v);
        }
        Ok(v)
    }

    async fn examine(&mut self, path: &str) -> Result<FolderState, SyncError> {
        let mut st = self.state();
        st.log(format!("examine:{path}"))?;
        let n = st.examines;
        st.examines += 1;
        if let Err(e) = st.folder_failure(path, "examine", n) {
            // A failed EXAMINE leaves no folder selected.
            st.selected = None;
            return Err(e);
        }
        st.selected = Some(path.to_string());
        let bump = st.bump_uidvalidity_at.filter(|(at, _)| *at == n);
        let f = st.selected()?;
        if let Some((_, v)) = bump {
            f.uidvalidity = v;
        }
        Ok(FolderState {
            uidvalidity: f.uidvalidity,
            uidnext: f
                .mails
                .keys()
                .max()
                .map_or(1, |m| m + 1)
                .max(f.uidnext_floor),
            exists: f.mails.len() as u32,
            highestmodseq: f.highestmodseq,
        })
    }

    async fn fetch_flags(
        &mut self,
        lo: u32,
        hi: u32,
    ) -> Result<Vec<(u32, Vec<String>)>, SyncError> {
        let mut st = self.state();
        st.log(format!("fetch_flags:{lo}..={hi}"))?;
        st.selected_failure("fetch_flags")?;
        if let Some(e) = st.fail_flags_once.take() {
            return Err(e);
        }
        Ok(st
            .selected()?
            .mails
            .range(lo..=hi)
            .map(|(u, m)| (*u, m.flags.clone()))
            .collect())
    }

    async fn fetch_headers(&mut self, lo: u32, hi: u32) -> Result<Vec<RemoteHeader>, SyncError> {
        let mut st = self.state();
        st.log(format!("fetch_headers:{lo}..={hi}"))?;
        st.selected_failure("fetch_headers")?;
        Ok(st
            .selected()?
            .mails
            .range(lo..=hi)
            .map(|(u, m)| RemoteHeader {
                uid: *u,
                flags: m.flags.clone(),
                size: 100,
                message_id: Some(m.message_id.clone()),
                subject: Some(format!("Betreff {u}")),
                date: Some(m.date),
                from: None,
                to: vec![],
                cc: vec![],
                parts: m.parts.clone(),
                in_reply_to: None,
                references: None,
            })
            .collect())
    }

    async fn fetch_parts(
        &mut self,
        uid: u32,
        parts: &[PartInfo],
    ) -> Result<Vec<(String, Vec<u8>)>, SyncError> {
        let mut st = self.state();
        st.log(format!("fetch_parts:{uid}"))?;
        let n = st.parts_calls;
        st.parts_calls += 1;
        if st.fail_parts_at.as_ref().is_some_and(|(at, _)| *at == n) {
            return Err(st.fail_parts_at.take().unwrap().1);
        }
        if st.fail_parts_for_uid == Some(uid) {
            return Err(SyncError::Protocol("kaputt".into()));
        }
        // Like a real server: a UID that no longer exists answers OK without any data.
        let Some(mail) = st.selected()?.mails.get(&uid).cloned() else {
            return Ok(vec![]);
        };
        Ok(parts
            .iter()
            .filter_map(|p| {
                mail.bodies
                    .get(&p.part)
                    .map(|b| (p.part.clone(), b.clone()))
            })
            .collect())
    }

    async fn fetch_part_full(
        &mut self,
        uid: u32,
        part: &str,
        _size: u32,
    ) -> Result<Option<Vec<u8>>, SyncError> {
        let mut st = self.state();
        st.log(format!("fetch_part_full:{uid}:{part}"))?;
        if st.fail_parts_for_uid == Some(uid) {
            return Err(SyncError::Protocol("kaputt".into()));
        }
        // A UID or part that no longer exists answers OK without any data.
        Ok(st
            .selected()?
            .mails
            .get(&uid)
            .and_then(|m| m.bodies.get(part).cloned()))
    }
}
