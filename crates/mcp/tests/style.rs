//! get_style_samples, save_style_guide, get_recipient_register and the writing style in
//! get_instructions, over real HTTP with the fakes.

mod common;

use common::{call_err, call_json, fx, Fx};
use mailbrain_core::db::activity::Kind;
use mailbrain_core::db::messages::{self, NewMessage};
use mailbrain_core::db::style_guides::{self, Generated, GuideSource};
use mailbrain_core::style::{samples, Register};
use serde_json::json;

const FORMAL: &str = "ich melde mich wegen des Termins und bitte Sie um eine kurze Rückmeldung zu den offenen Punkten.";
const PERSONAL: &str = "ich melde mich wegen des Termins und bitte dich um eine kurze Rückmeldung zu den offenen Punkten.";

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// Adds a sent mail `age` days old to the Sent folder `sent`.
fn sent_mail(fx: &Fx, sent: i64, key: &str, age: i64, to: &str, text: &str) {
    fx.db
        .write(|c| {
            let m = NewMessage {
                message_key: key.into(),
                message_id_header: None,
                from: None,
                to: vec![],
                cc: vec![],
                subject: Some("Termin".into()),
                date: Some(now() - age * 86_400),
                in_reply_to: None,
                references: None,
            };
            let (id, _) = messages::upsert_message(c, &m, 1)?;
            messages::upsert_location(c, id, sent, 1000 + id as u32, &[], &[])?;
            c.execute(
                "UPDATE messages SET to_json = ?1, clean_text = ?2 WHERE id = ?3",
                rusqlite::params![json!([{"name": "", "addr": to}]).to_string(), text, id],
            )?;
            Ok(())
        })
        .unwrap();
}

fn six_formal(fx: &Fx, sent: i64) {
    for i in 0..6 {
        sent_mail(
            fx,
            sent,
            &format!("f{i}"),
            i,
            &format!("f{i}@x.at"),
            &format!("Sehr geehrte Frau Muster,\n\n{FORMAL} Nummer-{i}\n\nFreundliche Grüße"),
        );
    }
}

fn save_guide(fx: &Fx, register: Register, text: &str) {
    fx.db
        .write(|c| {
            style_guides::save_generated(
                c,
                fx.acc,
                register,
                &Generated {
                    text,
                    source: GuideSource::Agent,
                    model: None,
                    sample_count: None,
                },
                1,
                false,
            )
        })
        .unwrap();
}

const BAD_REGISTER: &str = "Invalid parameter \"register\": expected \"formal\" or \"personal\".";

#[tokio::test(flavor = "multi_thread")]
async fn style_samples_returns_task_and_samples_under_mail_content() {
    let fx = fx().await;
    let w = fx.writable(1);
    six_formal(&fx, w.sent);
    let client = fx.connect().await;
    let r = call_json(
        &client,
        "get_style_samples",
        json!({"account_id": fx.acc, "register": "formal"}),
    )
    .await;
    assert_eq!(r["account_id"], json!(fx.acc));
    assert_eq!(r["register"], json!("formal"));
    let task = r["task"].as_str().unwrap();
    assert!(task.contains("formellen (Sie)"), "{r}");
    assert!(task.contains("mail_content"), "{task}");
    assert!(!task.contains("BEGIN DATEN"), "{task}");
    assert_eq!(
        r["next_step"],
        json!("Write the guide as described in task, then call save_style_guide with account_id, register and the guide text.")
    );
    assert_eq!(r["mail_content"]["stats"]["mails_used"], json!(6));
    let samples = r["mail_content"]["samples"].as_array().unwrap();
    assert_eq!(samples.len(), 6);
    assert!(samples[0]["text"].as_str().unwrap().contains("Termins"));
    assert!(samples[0]["date"].as_str().unwrap().contains('T'));
    assert!(r.get("samples").is_none());
    let row = &fx.log()[0];
    assert_eq!(row.tool, "get_style_samples");
    assert_eq!(row.kind, Kind::Read);

    let e = call_err(
        &client,
        "get_style_samples",
        json!({"account_id": fx.acc, "register": "casual"}),
    )
    .await;
    assert_eq!(e, BAD_REGISTER);
    assert_eq!(
        call_err(
            &client,
            "get_style_samples",
            json!({"account_id": 999, "register": "formal"})
        )
        .await,
        "No account with id 999."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn style_samples_too_few_is_not_an_error() {
    let fx = fx().await;
    let w = fx.writable(1);
    six_formal(&fx, w.sent);
    let client = fx.connect().await;
    let r = call_json(
        &client,
        "get_style_samples",
        json!({"account_id": fx.acc, "register": "personal"}),
    )
    .await;
    assert_eq!(r["enough"], json!(false));
    assert_eq!(r["found"], json!(0));
    assert_eq!(r["not_indexed"], json!(0));
    let message = r["message"].as_str().unwrap();
    assert!(message.contains("personal"), "{r}");
    assert!(
        message.contains(&format!("at least {} are needed", samples::MIN_SAMPLES)),
        "{message}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn style_samples_without_sent_folder_is_readable_error() {
    let fx = fx().await;
    let client = fx.connect().await;
    let e = call_err(
        &client,
        "get_style_samples",
        json!({"account_id": fx.acc, "register": "formal"}),
    )
    .await;
    assert_eq!(
        e,
        "The account has no Sent folder; the user can set it in Mailbrain under Ordner."
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Task 4: the tools check the caller's grants, not the account level"]
async fn save_style_guide_logged_as_write_and_needs_level_2() {
    let fx = fx().await;
    let client = fx.connect().await;
    let e = call_err(
        &client,
        "save_style_guide",
        json!({"account_id": fx.acc, "register": "formal", "text": "Siezt, knapp."}),
    )
    .await;
    assert!(e.contains("save_style_guide needs level 2"), "{e}");

    fx.writable(2);
    let r = call_json(
        &client,
        "save_style_guide",
        json!({"account_id": fx.acc, "register": "formal", "text": "Siezt, knapp."}),
    )
    .await;
    assert_eq!(
        r["message"],
        json!(format!(
            "Saved the formal style guide for account {}.",
            fx.acc
        ))
    );
    let guide = fx
        .db
        .read(|c| style_guides::get(c, fx.acc, Register::Formal))
        .unwrap()
        .unwrap();
    assert_eq!(guide.text, "Siezt, knapp.");
    let log = fx.log();
    assert_eq!(log[0].tool, "save_style_guide");
    assert_eq!(log[0].kind, Kind::Write);
    assert!(log[0].ok);

    let e = call_err(
        &client,
        "save_style_guide",
        json!({"account_id": fx.acc, "register": "x", "text": "t"}),
    )
    .await;
    assert_eq!(e, BAD_REGISTER);
}

#[tokio::test(flavor = "multi_thread")]
async fn instructions_include_style_guides_and_rule() {
    let fx = fx().await;
    save_guide(&fx, Register::Formal, "Siezt, knapp.");
    let client = fx.connect().await;
    let r = call_json(&client, "get_instructions", json!({})).await;
    assert_eq!(r["accounts"][0]["account_id"], json!(fx.acc));
    assert_eq!(
        r["accounts"][0]["writing_style"],
        json!({"formal": "Siezt, knapp.", "personal": "not generated yet"})
    );
    assert_eq!(
        r["writing_style_rule"],
        json!("When you write an email on the user's behalf, follow their writing style for that account. Use the personal guide if the user has addressed the recipient with \"du\" before, otherwise the formal one; unknown recipients get the formal one. When replying to an email in which the recipient addresses the user with \"du\", use the personal guide. Check with get_recipient_register. When writing in English, carry the style over in spirit. If one guide is \"not generated yet\", use the other one.")
    );
    assert!(r.get("mail_content").is_none());
    let r = call_json(&client, "get_instructions", json!({"account_id": fx.acc})).await;
    assert_eq!(
        r["accounts"][0]["writing_style"]["formal"],
        json!("Siezt, knapp.")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn instructions_without_guides_have_no_rule() {
    let fx = fx().await;
    let client = fx.connect().await;
    let r = call_json(&client, "get_instructions", json!({})).await;
    assert_eq!(r["accounts"], json!([]));
    assert!(r.get("writing_style_rule").is_none());
    // an explicitly requested account is shown, but without a guide there is no rule
    let r = call_json(&client, "get_instructions", json!({"account_id": fx.acc})).await;
    assert_eq!(
        r["accounts"][0]["writing_style"],
        json!({"formal": "not generated yet", "personal": "not generated yet"})
    );
    assert!(r.get("writing_style_rule").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn recipient_register_tool() {
    let fx = fx().await;
    let w = fx.writable(1);
    sent_mail(
        &fx,
        w.sent,
        "p1",
        3,
        "Eva@x.at",
        &format!("Hallo Eva,\n\n{PERSONAL}\n\nLiebe Grüße"),
    );
    let client = fx.connect().await;
    let r = call_json(
        &client,
        "get_recipient_register",
        json!({"account_id": fx.acc, "address": "eva@x.at"}),
    )
    .await;
    assert_eq!(r["address"], json!("eva@x.at"));
    assert_eq!(r["register"], json!("personal"));
    assert_eq!(r["mails"], json!(1));
    assert!(r["last_date"].as_str().unwrap().contains('T'));
    assert!(r.get("mail_content").is_none());
    let r = call_json(
        &client,
        "get_recipient_register",
        json!({"account_id": fx.acc, "address": "fremd@x.at"}),
    )
    .await;
    assert_eq!(r["register"], json!("unknown"));
    assert_eq!(r["mails"], json!(0));
    assert_eq!(r["last_date"], json!(null));
    assert_eq!(fx.log()[0].kind, Kind::Read);
}
