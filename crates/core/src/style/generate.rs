//! Generates a style guide by sending the collected samples to the configured
//! OpenAI-compatible endpoint.

use std::time::Duration;

use super::prompt::{system_prompt, user_message};
use super::samples::{collect, SamplesError};
use super::Register;
use crate::db::llm_servers::{self, Task};
use crate::db::settings;
use crate::db::style_guides::{
    self, ConfirmedEdit, Generated, GuideSource, SaveOutcome, STYLE_GUIDE_MAX_CHARS,
};
use crate::i18n::message::{Code, UiMessage};
use crate::llm::{self, Endpoint, LlmError};
use crate::secrets::SecretStore;
use crate::util::unix_now;
use crate::{Db, Error};

/// A local model may need minutes to read a long prompt before the first piece arrives, and a
/// thinking model may think for a long time before it writes.
const CHAT_LIMITS: llm::StreamLimits = llm::StreamLimits {
    idle: Duration::from_secs(15 * 60),
    total: Duration::from_secs(60 * 60),
};

#[derive(Debug, thiserror::Error)]
pub enum GenerateError {
    #[error(transparent)]
    Samples(#[from] SamplesError),
    #[error("no endpoint configured")]
    NoEndpoint,
    #[error(transparent)]
    Llm(#[from] LlmError),
    #[error("generated guide is too long")]
    TooLong,
    #[error("the guide was edited by the user")]
    EditedByUser,
    #[error(transparent)]
    Db(Error),
}

impl GenerateError {
    /// What the app shows, in the language of the window.
    pub fn message(&self) -> UiMessage {
        let m = UiMessage::new;
        match self {
            GenerateError::Samples(SamplesError::NoSentFolder) => m(Code::GenerateNoSentFolder),
            GenerateError::Samples(SamplesError::TooFew { found, not_indexed }) => {
                match *not_indexed {
                    0 => m(Code::GenerateTooFew).with("found", *found),
                    1 => m(Code::GenerateTooFewOne).with("found", *found),
                    n => m(Code::GenerateTooFewMany)
                        .with("found", *found)
                        .with("not_indexed", n),
                }
            }
            GenerateError::Samples(SamplesError::Db(e)) | GenerateError::Db(e) => {
                m(Code::GenerateDb).with("detail", e.to_string())
            }
            GenerateError::NoEndpoint => m(Code::GenerateNoEndpoint),
            GenerateError::Llm(e) => e.message(),
            GenerateError::TooLong => m(Code::GenerateTooLong).with("max", STYLE_GUIDE_MAX_CHARS),
            GenerateError::EditedByUser => m(Code::RefusalStyleGuideEdited),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerateSummary {
    pub sample_count: u32,
    pub english_skipped: u32,
    pub model: String,
}

/// A panicked blocking task.
fn join_err(e: tokio::task::JoinError) -> GenerateError {
    GenerateError::Db(Error::Internal(e.to_string()))
}

/// Generates and stores the guide of `register` for the account. An edited guide is never
/// replaced: it is checked before the model is called and again when saving, so a manual
/// save during the run wins. To regenerate an edited guide, lift the mark first
/// (`style_guides::clear_edited`) or pass the user's permission to
/// [`generate_with_progress`].
pub async fn generate(
    db: &Db,
    secrets: &dyn SecretStore,
    account_id: i64,
    register: Register,
) -> Result<GenerateSummary, GenerateError> {
    generate_with_progress(db, secrets, account_id, register, None, &|_| {}).await
}

/// Where a generation stands, for the progress shown while it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    /// Picking and preparing the sent mails.
    Collecting,
    /// The mails are with the model; nothing has come back yet (a local model reads the whole
    /// prompt first, which can take minutes).
    Reading { mails: u32, chars: u32 },
    /// The model is answering: characters of its thinking and of the guide so far.
    Writing {
        mails: u32,
        chars: u32,
        thinking_chars: u32,
        answer_chars: u32,
    },
}

/// [`generate`] that reports its progress; the answer is streamed when the endpoint can.
/// `confirmed` is the edited guide the user agreed to replace: it is replaced (and its mark
/// lifted) only when the new guide is saved, and only while it is unchanged.
pub async fn generate_with_progress(
    db: &Db,
    secrets: &dyn SecretStore,
    account_id: i64,
    register: Register,
    confirmed: Option<ConfirmedEdit>,
    on_progress: &(dyn Fn(Progress) + Send + Sync),
) -> Result<GenerateSummary, GenerateError> {
    on_progress(Progress::Collecting);
    let read_db = db.clone();
    let allowed = confirmed.clone();
    let (task, samples) = tokio::task::spawn_blocking(move || {
        read_db
            .read(|c| {
                let Some(task) = llm_servers::endpoint_for(c, Task::Style)? else {
                    return Ok(Err(GenerateError::NoEndpoint));
                };
                let refused = style_guides::get(c, account_id, register)?.is_some_and(|g| {
                    g.edited_by_user && !allowed.as_ref().is_some_and(|e| e.covers(&g))
                });
                if refused {
                    return Ok(Err(GenerateError::EditedByUser));
                }
                let budget = settings::get_style_char_budget(c)? as usize;
                Ok(collect(c, account_id, register, budget, unix_now())
                    .map(|s| (task, s))
                    .map_err(GenerateError::from))
            })
            .map_err(GenerateError::Db)
    })
    .await
    .map_err(join_err)???;

    let api_key = secrets
        .get_secret(&task.key_ref)
        .map_err(GenerateError::Db)?
        .filter(|k| !k.is_empty());
    let ep = Endpoint {
        base_url: task.base_url,
        model: task.model,
        api_key,
        no_thinking: task.no_thinking,
        max_tokens: None,
    };
    let user = user_message(&samples);
    let mails = samples.samples.len() as u32;
    let chars = user.chars().count() as u32;
    on_progress(Progress::Reading { mails, chars });
    let reply = llm::chat_streaming(
        &ep,
        &system_prompt(register),
        &user,
        CHAT_LIMITS,
        &|p: llm::StreamProgress| {
            on_progress(Progress::Writing {
                mails,
                chars,
                thinking_chars: p.thinking_chars as u32,
                answer_chars: p.answer_chars as u32,
            })
        },
    )
    .await?;
    let text = reply.trim();
    if text.is_empty() {
        return Err(LlmError::Empty.into());
    }
    if text.chars().count() > STYLE_GUIDE_MAX_CHARS {
        return Err(GenerateError::TooLong);
    }

    let summary = GenerateSummary {
        sample_count: samples.samples.len() as u32,
        english_skipped: samples.stats.english_skipped,
        model: ep.model,
    };
    let write_db = db.clone();
    let (text, model, count) = (text.to_owned(), summary.model.clone(), summary.sample_count);
    let outcome = tokio::task::spawn_blocking(move || {
        write_db.write(|c| {
            let overwrite = style_guides::get(c, account_id, register)?.is_some_and(|g| {
                g.edited_by_user && confirmed.as_ref().is_some_and(|e| e.covers(&g))
            });
            style_guides::save_generated(
                c,
                account_id,
                register,
                &Generated {
                    text: &text,
                    source: GuideSource::Endpoint,
                    model: Some(&model),
                    sample_count: Some(count),
                },
                unix_now(),
                overwrite,
            )
        })
    })
    .await
    .map_err(join_err)?
    .map_err(GenerateError::Db)?;
    match outcome {
        SaveOutcome::Saved => Ok(summary),
        SaveOutcome::EditedByUser => Err(GenerateError::EditedByUser),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::accounts;
    use crate::db::folders::{self, FolderRole};
    use crate::db::llm_servers::{self, Assignment, Task};
    use crate::db::testutil::{add_sent, new_account};
    use crate::llm::mock::{Mock, Reply};
    use crate::secrets::MemoryStore;

    const DAY: i64 = 86_400;

    struct Fx {
        db: Db,
        account: i64,
    }

    /// Adds a server at `base_url` and assigns `task` to it with the model `model-x`.
    fn assign_task(c: &rusqlite::Connection, task: Task, name: &str, base_url: &str) -> i64 {
        let s = llm_servers::add(c, name, base_url, 1).unwrap();
        llm_servers::assign(
            c,
            task,
            Some(&Assignment {
                server_id: s.id,
                model: "model-x".into(),
                no_thinking: false,
            }),
        )
        .unwrap();
        s.id
    }

    /// An account with six formal sent mails and the style task on a server at `base_url`.
    fn fx(base_url: &str) -> Fx {
        let db = Db::open_in_memory().unwrap();
        let account = db
            .write(|c| {
                let a = accounts::insert(c, &new_account("me@x.at"), 1)?;
                let f = folders::upsert(c, a, "Sent", Some(FolderRole::Sent))?;
                for i in 0..6 {
                    add_sent(
                        c,
                        &format!("k{i}"),
                        unix_now() - (i + 1) * DAY,
                        f,
                        i as u32 + 1,
                        &[&format!("p{i}@y.at")],
                        &[],
                        &format!("Anfrage {i}"),
                        Some(&format!(
                            "ich melde mich wegen des Termins Nummer {i} und bitte Sie um eine kurze Rückmeldung zu den offenen Punkten."
                        )),
                    );
                }
                assign_task(c, Task::Style, "Style server", base_url);
                Ok(a)
            })
            .unwrap();
        Fx { db, account }
    }

    impl Fx {
        fn guide(&self) -> Option<style_guides::StyleGuide> {
            self.db
                .read(|c| style_guides::get(c, self.account, Register::Formal))
                .unwrap()
        }

        async fn run(&self) -> Result<GenerateSummary, GenerateError> {
            generate(
                &self.db,
                &MemoryStore::default(),
                self.account,
                Register::Formal,
            )
            .await
        }
    }

    #[tokio::test]
    async fn generate_saves_endpoint_guide() {
        let mock = Mock::start(Reply::chat("## Anrede\nSehr geehrte Frau X")).await;
        let fx = fx(&mock.base_url);
        let summary = fx.run().await.unwrap();
        assert_eq!(summary.sample_count, 6);
        assert_eq!(summary.model, "model-x");
        let g = fx.guide().unwrap();
        assert_eq!(g.text, "## Anrede\nSehr geehrte Frau X");
        assert_eq!(g.source, GuideSource::Endpoint);
        assert_eq!(g.model.as_deref(), Some("model-x"));
        assert_eq!(g.sample_count, Some(6));
        assert!(!g.edited_by_user);
        let req = &mock.requests()[0];
        assert!(req.contains("BEGIN DATEN"));
        assert!(req.contains("formellen (Sie)"));
    }

    #[tokio::test]
    async fn generate_reports_progress_while_streaming() {
        let mock = Mock::start(Reply::stream(&["## Anrede", "\nSehr geehrte"])).await;
        let fx = fx(&mock.base_url);
        let seen = std::sync::Mutex::new(Vec::new());
        generate_with_progress(
            &fx.db,
            &MemoryStore::default(),
            fx.account,
            Register::Formal,
            None,
            &|p| seen.lock().unwrap().push(p),
        )
        .await
        .unwrap();
        assert_eq!(fx.guide().unwrap().text, "## Anrede\nSehr geehrte");
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0], Progress::Collecting);
        let Progress::Reading { mails, chars } = seen[1] else {
            panic!("{seen:?}")
        };
        assert_eq!(mails, 6);
        assert!(chars > 0);
        assert_eq!(
            seen[3],
            Progress::Writing {
                mails,
                chars,
                thinking_chars: 0,
                answer_chars: 22
            }
        );
    }

    #[tokio::test]
    async fn generate_refuses_edited_without_calling_model() {
        let mock = Mock::start(Reply::chat("neu")).await;
        let fx = fx(&mock.base_url);
        fx.db
            .write(|c| {
                style_guides::save_manual(c, fx.account, Register::Formal, "von Hand", 5)?;
                Ok(())
            })
            .unwrap();
        assert!(matches!(fx.run().await, Err(GenerateError::EditedByUser)));
        assert_eq!(mock.connections(), 0);
        assert_eq!(fx.guide().unwrap().text, "von Hand");
        // With the mark lifted the model is called and the guide replaced.
        fx.db
            .write(|c| style_guides::clear_edited(c, fx.account, Register::Formal))
            .unwrap();
        fx.run().await.unwrap();
        assert_eq!(mock.connections(), 1);
        assert_eq!(fx.guide().unwrap().text, "neu");
    }

    #[tokio::test]
    async fn generate_replaces_only_the_confirmed_edit() {
        let mock = Mock::start(Reply::chat("neu")).await;
        let fx = fx(&mock.base_url);
        let edit = |text: &str, ts: i64| {
            fx.db
                .write(|c| style_guides::save_manual(c, fx.account, Register::Formal, text, ts))
                .unwrap();
        };
        let store = MemoryStore::default();
        let run = |confirmed| {
            generate_with_progress(
                &fx.db,
                &store,
                fx.account,
                Register::Formal,
                confirmed,
                &|_| {},
            )
        };
        edit("von Hand", 5);
        let confirmed = ConfirmedEdit::of(&fx.guide().unwrap());
        // A later edit is not covered: refused before the model is called.
        edit("später von Hand", 6);
        assert!(matches!(
            run(confirmed.clone()).await,
            Err(GenerateError::EditedByUser)
        ));
        assert_eq!(mock.connections(), 0);
        assert_eq!(fx.guide().unwrap().text, "später von Hand");

        let confirmed = ConfirmedEdit::of(&fx.guide().unwrap());
        run(confirmed).await.unwrap();
        let g = fx.guide().unwrap();
        assert_eq!(g.text, "neu");
        assert!(!g.edited_by_user);
    }

    #[tokio::test]
    async fn generate_bad_response_saves_nothing() {
        let mock = Mock::start(Reply::json("<html>kein JSON</html>")).await;
        let fx = fx(&mock.base_url);
        assert!(matches!(
            fx.run().await,
            Err(GenerateError::Llm(LlmError::BadResponse))
        ));
        assert!(fx.guide().is_none());
    }

    #[tokio::test]
    async fn generate_too_long_saves_nothing() {
        let mock = Mock::start(Reply::chat(&"x".repeat(STYLE_GUIDE_MAX_CHARS + 1))).await;
        let fx = fx(&mock.base_url);
        assert!(matches!(fx.run().await, Err(GenerateError::TooLong)));
        assert!(fx.guide().is_none());
    }

    #[tokio::test]
    async fn generate_without_endpoint() {
        let fx = fx("http://127.0.0.1:1/v1");
        fx.db
            .write(|c| llm_servers::assign(c, Task::Style, None))
            .unwrap();
        assert!(matches!(fx.run().await, Err(GenerateError::NoEndpoint)));
    }

    #[tokio::test]
    async fn generate_uses_the_style_server_and_its_key() {
        let style_mock = Mock::start(Reply::chat("Anleitung")).await;
        let spam_mock = Mock::start(Reply::chat("90\nx")).await;
        let fx = fx(&style_mock.base_url);
        let spam_server = fx
            .db
            .write(|c| {
                Ok(assign_task(
                    c,
                    Task::Spam,
                    "Spam server",
                    &spam_mock.base_url,
                ))
            })
            .unwrap();
        let store = MemoryStore::default();
        let key_of = |id: i64| {
            fx.db
                .read(|c| Ok(llm_servers::get(c, id)?.unwrap().key_ref))
                .unwrap()
        };
        let style_server = fx
            .db
            .read(|c| Ok(llm_servers::assignment(c, Task::Style)?.unwrap().server_id))
            .unwrap();
        store.set_secret(&key_of(style_server), "stylekey").unwrap();
        store.set_secret(&key_of(spam_server), "spamkey").unwrap();
        generate(&fx.db, &store, fx.account, Register::Formal)
            .await
            .unwrap();
        let req = style_mock.requests()[0].to_lowercase();
        assert!(req.contains("authorization: bearer stylekey"), "{req}");
        assert!(spam_mock.requests().is_empty());
    }

    #[tokio::test]
    async fn generate_unknown_account_has_no_sent_folder() {
        let mock = Mock::start(Reply::chat("x")).await;
        let fx = fx(&mock.base_url);
        let err = generate(&fx.db, &MemoryStore::default(), 999, Register::Formal)
            .await
            .unwrap_err();
        // No Sent folder for an unknown account, so the model is never called.
        assert!(matches!(
            err,
            GenerateError::Samples(SamplesError::NoSentFolder)
        ));
        assert_eq!(mock.connections(), 0);
    }

    #[tokio::test]
    async fn generate_account_deleted_during_model_call_writes_nothing() {
        let mock = Mock::start(Reply::ChatAfter {
            content: "Anleitung".into(),
            pause: Duration::from_millis(500),
        })
        .await;
        let fx = fx(&mock.base_url);
        let deleter = async {
            while mock.connections() == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            fx.db.write(|c| accounts::delete(c, fx.account)).unwrap();
        };
        let (res, ()) = tokio::join!(fx.run(), deleter);
        assert!(
            matches!(res, Err(GenerateError::Db(Error::NotFound))),
            "{res:?}"
        );
        assert!(fx.guide().is_none());
    }

    #[test]
    fn too_few_message_names_unindexed_mails_by_variant() {
        let few = |not_indexed| {
            GenerateError::Samples(SamplesError::TooFew {
                found: 3,
                not_indexed,
            })
            .message()
        };
        assert_eq!(
            few(0),
            UiMessage::new(Code::GenerateTooFew).with("found", 3)
        );
        assert_eq!(
            few(1),
            UiMessage::new(Code::GenerateTooFewOne).with("found", 3)
        );
        assert_eq!(
            few(7),
            UiMessage::new(Code::GenerateTooFewMany)
                .with("found", 3)
                .with("not_indexed", 7)
        );
    }

    #[test]
    fn other_generate_errors_become_messages() {
        assert_eq!(
            GenerateError::Samples(SamplesError::NoSentFolder).message(),
            UiMessage::new(Code::GenerateNoSentFolder)
        );
        assert_eq!(
            GenerateError::NoEndpoint.message(),
            UiMessage::new(Code::GenerateNoEndpoint)
        );
        assert_eq!(
            GenerateError::TooLong.message(),
            UiMessage::new(Code::GenerateTooLong).with("max", STYLE_GUIDE_MAX_CHARS)
        );
        assert_eq!(
            GenerateError::EditedByUser.message(),
            UiMessage::new(Code::RefusalStyleGuideEdited)
        );
        assert_eq!(
            GenerateError::Llm(LlmError::Auth).message(),
            LlmError::Auth.message()
        );
    }
}
