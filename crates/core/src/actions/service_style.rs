//! Writing style guides written by the agent (level 2).

use serde_json::json;

use super::*;
use crate::db::style_guides::{self, Generated, GuideSource, SaveOutcome, STYLE_GUIDE_MAX_CHARS};
use crate::style::Register;
use crate::util::unix_now;

impl ActionService {
    /// Level 2. Stores `text` as the agent-written style guide of `account_id` for `register`.
    /// A guide the user edited by hand is never overwritten (`StyleGuideEditedByUser`), nor
    /// is empty or too long text accepted.
    pub async fn save_style_guide(
        &self,
        account_id: i64,
        register: Register,
        text: String,
        grants: &Grants,
    ) -> Result<ActionOutcome, ActionRefusal> {
        self.account(account_id, 2, grants).await?;
        let guard = self.lock(account_id).await;

        let text = text.trim().to_string();
        if text.is_empty() {
            return Err(ActionRefusal::StyleGuideEmpty);
        }
        if text.chars().count() > STYLE_GUIDE_MAX_CHARS {
            return Err(ActionRefusal::StyleGuideTooLong);
        }
        let now = unix_now();
        let outcome = self
            .write(move |c| {
                let g = Generated {
                    text: &text,
                    source: GuideSource::Agent,
                    model: None,
                    sample_count: None,
                };
                style_guides::save_generated(c, account_id, register, &g, now, false)
            })
            .await?;
        if outcome == SaveOutcome::EditedByUser {
            return Err(ActionRefusal::StyleGuideEditedByUser);
        }
        // Released first: a hook that blocks or panics cannot hold the account lock.
        drop(guard);
        if let Some(hook) = self.style_hook.get() {
            hook(account_id);
        }
        let summary = match register {
            Register::Formal => Code::StyleSavedFormal,
            Register::Personal => Code::StyleSavedPersonal,
        };
        Ok(ActionOutcome {
            summary: UiMessage::new(summary),
            result: json!({ "account_id": account_id, "register": register.as_str() }),
            undo: None,
            account_id,
            message_id: None,
        })
    }
}
