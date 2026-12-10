//! Undo of moves and flag changes (app only). An undo writes its own activity row while it
//! still holds the account lock, so a second undo of the same action is always refused.

use serde_json::json;

use super::*;
use crate::db::activity::{ActivityDetail, Kind, NewActivity, CLIENT_USER};
use crate::db::spam;

/// Finds the UID of the mail an undo of a move acts on: the stored one when its UIDVALIDITY
/// is still current, else by Message-ID. `HEADER` is a substring search: one hit is used;
/// with several hits only one that is a stored location of the mail in that folder counts.
/// `Gone` when it cannot be determined.
async fn find_moved(
    conn: &mut dyn ImapActions,
    folder: &Folder,
    uidvalidity: u32,
    uid_after: Option<(u32, u32)>,
    header: Option<&str>,
    stored: &[u32],
) -> Result<u32, ActionError> {
    if let Some((v, uid)) = uid_after {
        if v == uidvalidity {
            return Ok(uid);
        }
    }
    let header = header.ok_or(ActionError::Gone)?;
    let hits = conn
        .search_message_id(&folder.path, uidvalidity, header)
        .await?;
    match hits.as_slice() {
        [] => Err(ActionError::Gone),
        [uid] => Ok(*uid),
        _ => hits
            .iter()
            .copied()
            .find(|u| stored.contains(u))
            .ok_or(ActionError::Gone),
    }
}

/// The undo data of a successful activity row.
fn undo_data(detail: ActivityDetail) -> Result<UndoData, ActionRefusal> {
    match detail.undo {
        Some(v) if detail.entry.ok => {
            serde_json::from_value(v).map_err(|_| ActionRefusal::UndoDataDamaged)
        }
        _ => Err(ActionRefusal::NotUndoable),
    }
}

fn ids(data: &UndoData) -> (i64, i64) {
    match data {
        UndoData::Move {
            account_id,
            message_id,
            ..
        }
        | UndoData::Flags {
            account_id,
            message_id,
            ..
        } => (*account_id, *message_id),
    }
}

impl ActionService {
    /// Reverses a move/archive/trash or a flag change (app only; the user acts, so no
    /// permission level applies). Refused when the mail is no longer where the action left it.
    /// Writes the `undo` activity row itself (client `user`, `{"undo_of": id}`), on
    /// success and on refusal; `now` is its timestamp and decides the undo window. Undoing a
    /// move of the spam filter also takes it back (`db::spam::take_back_by_activity`).
    pub async fn undo(&self, activity_id: i64, now: i64) -> Result<ActionOutcome, ActionRefusal> {
        // Only this lookup's `NotFound` means the entry is unknown.
        let (data, spam_move) = match self
            .read(move |c| activity::get(c, activity_id, now))
            .await
            .map_err(|e| match e {
                ActionRefusal::NotFound => ActionRefusal::UndoEntryUnknown,
                other => other,
            })
            .and_then(|detail| {
                let spam_move = detail.entry.tool == crate::spam::TOOL;
                undo_data(detail).map(|data| (data, spam_move))
            }) {
            Ok(found) => found,
            Err(refusal) => {
                let r = Err(refusal);
                // A failed log write cannot make a refusal worse; it is still returned.
                let _ = self.log_undo(activity_id, now, None, None, &r).await;
                return r;
            }
        };
        let (account_id, message_id) = ids(&data);
        let _guard = self.lock(account_id).await;
        let r = self.undo_locked(activity_id, now, data).await;
        if spam_move && r.is_ok() {
            // The mail is back; its sender is known from now on. The move is done either way:
            // a failed write only loses that memory, and a new copy of the mail is still
            // recognised by its Message-ID (`spam_moves`).
            let _ = self
                .write(move |c| spam::take_back_by_activity(c, activity_id))
                .await;
        }
        let logged = self
            .log_undo(activity_id, now, Some(account_id), Some(message_id), &r)
            .await;
        match (r, logged) {
            (Ok(_), Err(_)) => Err(ActionRefusal::UndoNotLogged),
            (r, _) => r,
        }
    }

    async fn log_undo(
        &self,
        activity_id: i64,
        now: i64,
        account_id: Option<i64>,
        message_id: Option<i64>,
        r: &Result<ActionOutcome, ActionRefusal>,
    ) -> Result<i64, ActionRefusal> {
        let (ok, result) = match r {
            Ok(o) => (true, o.summary.clone()),
            Err(e) => (false, e.message()),
        };
        self.write(move |c| {
            activity::append(
                c,
                &NewActivity {
                    ts: now,
                    client_id: None,
                    client_name: CLIENT_USER,
                    tool: "undo",
                    kind: Kind::Write,
                    account_id,
                    message_id,
                    params: &json!({ "undo_of": activity_id }),
                    ok,
                    result: &result,
                    undo: None,
                },
            )
        })
        .await
    }

    async fn undo_locked(
        &self,
        activity_id: i64,
        now: i64,
        data: UndoData,
    ) -> Result<ActionOutcome, ActionRefusal> {
        // Checked inside the lock: a second undo of the same action is refused.
        let entry = self
            .read(move |c| activity::get(c, activity_id, now))
            .await?
            .entry;
        if entry.undone {
            return Err(ActionRefusal::AlreadyUndone);
        }
        if !entry.undo_available {
            return Err(ActionRefusal::UndoExpired);
        }
        let (account_id, message_id) = ids(&data);
        let account = self.read(move |c| accounts::get(c, account_id)).await?;
        match data {
            UndoData::Move {
                from_folder_id,
                to_folder_id,
                uid_after,
                uidvalidity_after,
                message_id_header,
                ..
            } => {
                let uid_after = uid_after.zip(uidvalidity_after).map(|(u, v)| (v, u));
                self.undo_move(
                    &account,
                    message_id,
                    from_folder_id,
                    to_folder_id,
                    uid_after,
                    message_id_header,
                )
                .await?;
            }
            UndoData::Flags {
                changed, before, ..
            } => self.undo_flags(&account, &changed, &before).await?,
        }
        Ok(ActionOutcome {
            summary: UiMessage::new(Code::Undone),
            result: json!({ "undo_of": activity_id, "message_id": message_id }),
            undo: None,
            account_id,
            message_id: Some(message_id),
        })
    }

    async fn undo_move(
        &self,
        account: &Account,
        message_id: i64,
        from_folder_id: i64,
        to_folder_id: i64,
        uid_after: Option<(u32, u32)>,
        header: Option<String>,
    ) -> Result<(), ActionRefusal> {
        let account_id = account.id;
        let (from, to, header, stored) = self
            .read(move |c| {
                let header = match header {
                    Some(h) => Some(h),
                    None => lookup::message_id_header(c, message_id)?,
                };
                Ok((
                    lookup::own_folder(c, account_id, from_folder_id)?,
                    lookup::own_folder(c, account_id, to_folder_id)?,
                    header,
                    lookup::uids_of(c, message_id, to_folder_id)?,
                ))
            })
            .await?;
        let to = to.ok_or(ActionRefusal::Gone)?;
        let from = from.ok_or(ActionRefusal::OriginalFolderGone)?;
        let Some(uv) = to.uidvalidity else {
            return Err(ActionRefusal::Gone);
        };

        let password = self.password(account_id).await?;
        let mut conn = self.connect(account, &password).await?;
        let caps = conn.capabilities().await.unwrap_or_default();
        // The mail goes back from `to` (where the action left it) to `from`.
        let stays =
            lookup::source_stays(lookup::is_gmail(caps.gmail, &account.imap_host), &to, &from);
        let r = async {
            let uid = find_moved(
                conn.as_mut(),
                &to,
                uv,
                uid_after,
                header.as_deref(),
                &stored,
            )
            .await?;
            let new = conn.move_uid(&to.path, uv, uid, &from.path).await?;
            Ok::<_, ActionError>((uid, new))
        }
        .await;
        conn.logout().await;
        let (uid, new) = r.map_err(|e| self.refuse(account_id, e))?;

        let back = new
            .filter(|(v, _)| Some(*v) == from.uidvalidity)
            .map(|(_, u)| u);
        let (to_id, from_id) = (to.id, from.id);
        // The server change is done; a failed local write only delays the local view.
        let _ = self
            .write(move |c| {
                let row = lookup::location_at(c, to_id, uid)?;
                if !stays {
                    lookup::delete_location(c, to_id, uid)?;
                }
                if let (Some(u), Some(row)) = (back, row) {
                    messages::upsert_location(
                        c,
                        row.message_id,
                        from_id,
                        u,
                        &row.flags,
                        &row.text_parts,
                    )?;
                }
                Ok(())
            })
            .await;
        self.changed(account_id);
        Ok(())
    }

    async fn undo_flags(
        &self,
        account: &Account,
        changed: &[String],
        before: &[FlagsBefore],
    ) -> Result<(), ActionRefusal> {
        let account_id = account.id;
        let ids: Vec<i64> = before.iter().map(|b| b.folder_id).collect();
        let folders: Vec<Option<Folder>> = self
            .read(move |c| {
                ids.iter()
                    .map(|id| lookup::own_folder(c, account_id, *id))
                    .collect()
            })
            .await?;
        let password = self.password(account_id).await?;
        let mut conn = self.connect(account, &password).await?;
        let mut restored: Vec<(i64, u32, Vec<String>, Vec<String>)> = Vec::new();
        let mut folder_changed = false;
        let mut failure = None;
        for (b, folder) in before.iter().zip(&folders) {
            let Some(folder) = folder
                .as_ref()
                .filter(|f| f.uidvalidity == Some(b.uidvalidity))
            else {
                folder_changed |= folder.is_some();
                continue;
            };
            let add: Vec<&str> = changed
                .iter()
                .filter(|f| b.flags.contains(f))
                .map(String::as_str)
                .collect();
            let remove: Vec<&str> = changed
                .iter()
                .filter(|f| !b.flags.contains(f))
                .map(String::as_str)
                .collect();
            match conn
                .set_flags(&folder.path, b.uidvalidity, b.uid, &add, &remove)
                .await
            {
                Ok(()) => restored.push((
                    b.folder_id,
                    b.uid,
                    add.iter().map(|s| s.to_string()).collect(),
                    remove.iter().map(|s| s.to_string()).collect(),
                )),
                Err(ActionError::Gone) => {}
                Err(ActionError::UidValidityChanged) => folder_changed = true,
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            }
        }
        conn.logout().await;

        let any = !restored.is_empty();
        if any {
            // The server change is done; a failed local write only delays the local view.
            let _ = self
                .write(move |c| {
                    for (folder, uid, add, remove) in &restored {
                        if let Some(row) = lookup::location_at(c, *folder, *uid)? {
                            let add: Vec<&str> = add.iter().map(String::as_str).collect();
                            let remove: Vec<&str> = remove.iter().map(String::as_str).collect();
                            let flags = lookup::apply_flags(&row.flags, &add, &remove);
                            messages::set_flags(c, *folder, *uid, &flags)?;
                        }
                    }
                    Ok(())
                })
                .await;
            self.changed(account_id);
        } else if folder_changed {
            self.changed(account_id);
        }
        if let Some(e) = failure {
            return Err(self.refuse(account_id, e));
        }
        if !any {
            return Err(if folder_changed {
                ActionRefusal::FolderChanged
            } else {
                ActionRefusal::Gone
            });
        }
        Ok(())
    }
}
