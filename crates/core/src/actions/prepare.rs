//! Turns agent input and stored drafts into composed mail (with signature and reply
//! context) plus the draft parts to keep.

use rusqlite::Connection;

use super::compose::{
    compose, forward_subject, parse_recipients, recipient_string, reply_recipients, reply_subject,
    Composed, FileAttachment, ForwardContext, InlineImage, Outgoing, ReplyContext, SignatureParts,
};
use super::lookup::{self, Original};
use super::refusal::{core_refusal, ActionRefusal};
use super::service::{ForwardRequest, NewMail, SignatureChoice};
use crate::db::accounts::{self, Account};
use crate::db::drafts::{Draft, NewDraft};
use crate::db::queue::{self, MAX_ATTEMPTS, STAGE_TEXT};
use crate::db::{settings, signatures};
use crate::i18n::{system_lang, Lang};
use crate::mail::model::Address;
use crate::Error;

/// The language of the texts Mailbrain adds to a mail: the agent's choice, else the account's
/// mail language, else the effective UI language.
pub(crate) fn mail_lang(
    c: &Connection,
    account_id: i64,
    language: Option<Lang>,
) -> crate::Result<Lang> {
    mail_lang_with(c, account_id, language, system_lang())
}

/// `mail_lang` with the system language given (the last step of the resolution).
pub(crate) fn mail_lang_with(
    c: &Connection,
    account_id: i64,
    language: Option<Lang>,
    system: Lang,
) -> crate::Result<Lang> {
    if let Some(l) = language {
        return Ok(l);
    }
    if let Some(l) = accounts::get_mail_language(c, account_id)? {
        return Ok(l);
    }
    Ok(settings::get_ui_language(c)?.effective(system))
}

/// The language a stored draft is recomposed in: the one it was composed with; a draft from
/// before it was stored (migration 017) was composed in German.
pub(crate) fn stored_lang(d: &Draft) -> Lang {
    d.mail_language.unwrap_or(Lang::De)
}

fn own_from(account: &Account) -> Address {
    Address {
        name: account.display_name.clone(),
        addr: account.address.clone(),
    }
}

fn resolve_signature(
    c: &Connection,
    account_id: i64,
    choice: SignatureChoice,
) -> crate::Result<Option<signatures::Signature>> {
    match choice {
        SignatureChoice::None => Ok(None),
        SignatureChoice::Default => signatures::default_for(c, account_id),
        SignatureChoice::Id(id) => match signatures::get(c, id) {
            Ok(s) if s.account_id == account_id => Ok(Some(s)),
            Ok(_) | Err(Error::NotFound) => Err(Error::Invalid(format!(
                "signature {id} does not belong to this account"
            ))),
            Err(e) => Err(e),
        },
    }
}

fn parts(c: &Connection, s: &signatures::Signature) -> crate::Result<SignatureParts> {
    if let Some(path) = s.file_path.as_deref() {
        // Read fresh each time; an unreadable file refuses the mail instead of sending it
        // without the signature the user chose.
        return crate::signature_file::load(path);
    }
    Ok(SignatureParts {
        text: s.text.clone(),
        html: s.html.clone(),
        images: signatures::images(c, s.id)?
            .into_iter()
            .map(|i| InlineImage {
                cid: i.cid,
                content_type: i.content_type,
                data: i.data,
            })
            .collect(),
    })
}

/// A usable address from a stored mail header: parseable, display name without control
/// characters.
fn usable(a: &Address) -> Option<Address> {
    parse_recipients(std::slice::from_ref(&a.addr)).ok()?;
    let name = a
        .name
        .as_deref()
        .map(|n| n.chars().filter(|c| !c.is_control()).collect::<String>())
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty());
    Some(Address {
        name,
        addr: a.addr.clone(),
    })
}

fn reply_context_of(o: &Original) -> ReplyContext {
    ReplyContext {
        message_id_header: o.message_id_header.clone(),
        parent_references: o.references_header.clone(),
        parent_in_reply_to: o.in_reply_to_header.clone(),
        date: o.date,
        from: o.from.as_ref().and_then(usable),
        quoted_text: o.body_text.clone().unwrap_or_default(),
    }
}

fn reply_context(c: &Connection, message_id: i64) -> crate::Result<Option<ReplyContext>> {
    Ok(lookup::original(c, message_id)?.map(|o| reply_context_of(&o)))
}

/// Why a forward of `message_id` cannot carry the original's text (it has none): the text
/// stage is still pending (a `text` queue entry with attempts left) or it failed for good.
pub(crate) fn missing_text(c: &Connection, message_id: i64) -> crate::Result<ActionRefusal> {
    Ok(
        match queue::attempts(c, "message", message_id, STAGE_TEXT)? {
            Some(n) if n < MAX_ATTEMPTS => ActionRefusal::TextPending,
            _ => ActionRefusal::TextUnavailable,
        },
    )
}

/// The forward block's data: the decoded original body, not the cleaned text. Refused while
/// the original has no decoded text, so a forward never goes out with an empty original.
fn forward_context(
    c: &Connection,
    message_id: i64,
    o: Original,
) -> Result<ForwardContext, ActionRefusal> {
    let Some(text) = o.body_text else {
        return Err(missing_text(c, message_id).map_err(core_refusal)?);
    };
    Ok(ForwardContext {
        subject: o.subject,
        date: o.date,
        from: o.from,
        to: o.to,
        cc: o.cc,
        text,
    })
}

pub(crate) fn prepare_new(
    c: &Connection,
    account: &Account,
    m: &NewMail,
    now: i64,
) -> crate::Result<(Composed, NewDraft)> {
    let sig = resolve_signature(c, account.id, m.signature)?;
    let lang = mail_lang(c, account.id, None)?;
    let composed = compose(
        Outgoing {
            from: own_from(account),
            to: parse_recipients(&m.to)?,
            cc: parse_recipients(&m.cc)?,
            bcc: parse_recipients(&m.bcc)?,
            subject: m.subject.clone(),
            text: m.text.clone(),
            signature: sig.as_ref().map(|s| parts(c, s)).transpose()?,
            reply: None,
            forward: None,
            attachments: vec![],
            lang,
        },
        now,
    )?;
    let draft = NewDraft {
        account_id: account.id,
        folder_id: None,
        uid: None,
        message_id_header: composed.message_id_header.clone(),
        to: m.to.clone(),
        cc: m.cc.clone(),
        bcc: m.bcc.clone(),
        subject: m.subject.clone(),
        text: m.text.clone(),
        signature_id: sig.map(|s| s.id),
        in_reply_to: None,
        forward_of: None,
        forward_attachments: false,
        is_forward: false,
        mail_language: Some(lang),
    };
    Ok((composed, draft))
}

/// How a reply is addressed and what it adds to the text.
pub(crate) struct ReplyOptions {
    pub reply_all: bool,
    pub signature: SignatureChoice,
    /// The agent's choice of language; `None`: the account's mail language.
    pub language: Option<Lang>,
}

pub(crate) fn prepare_reply(
    c: &Connection,
    account: &Account,
    message_id: i64,
    text: &str,
    opts: ReplyOptions,
    now: i64,
) -> crate::Result<(Composed, NewDraft)> {
    let o = lookup::original(c, message_id)?.ok_or(Error::NotFound)?;
    let Some(from) = o.from.as_ref().and_then(usable) else {
        return Err(Error::Invalid(
            "the original email has no sender address to reply to".into(),
        ));
    };
    let others = |l: &[Address]| l.iter().filter_map(usable).collect::<Vec<_>>();
    let (to, cc) = reply_recipients(
        Some(&from),
        &others(&o.to),
        &others(&o.cc),
        &account.address,
        opts.reply_all,
    );
    let sig = resolve_signature(c, account.id, opts.signature)?;
    let lang = mail_lang(c, account.id, opts.language)?;
    let subject = reply_subject(o.subject.as_deref());
    let composed = compose(
        Outgoing {
            from: own_from(account),
            to: to.clone(),
            cc: cc.clone(),
            bcc: vec![],
            subject: subject.clone(),
            text: text.to_string(),
            signature: sig.as_ref().map(|s| parts(c, s)).transpose()?,
            reply: Some(reply_context_of(&o)),
            forward: None,
            attachments: vec![],
            lang,
        },
        now,
    )?;
    let draft = NewDraft {
        account_id: account.id,
        folder_id: None,
        uid: None,
        message_id_header: composed.message_id_header.clone(),
        to: to.iter().map(recipient_string).collect(),
        cc: cc.iter().map(recipient_string).collect(),
        bcc: vec![],
        subject,
        text: text.to_string(),
        signature_id: sig.map(|s| s.id),
        in_reply_to: Some(message_id),
        forward_of: None,
        forward_attachments: false,
        is_forward: false,
        mail_language: Some(lang),
    };
    Ok((composed, draft))
}

/// A forward of `req.message_id` with the given (already fetched) attachments. `NotFound`
/// when the original is gone; `TextPending`/`TextUnavailable` while it has no decoded text.
pub(crate) fn prepare_forward(
    c: &Connection,
    account: &Account,
    req: &ForwardRequest,
    files: Vec<FileAttachment>,
    lang: Lang,
    now: i64,
) -> Result<(Composed, NewDraft), ActionRefusal> {
    let o = lookup::original(c, req.message_id)
        .map_err(core_refusal)?
        .ok_or(ActionRefusal::NotFound)?;
    let subject = forward_subject(o.subject.as_deref(), lang);
    let forward = forward_context(c, req.message_id, o)?;
    let sig = resolve_signature(c, account.id, req.signature).map_err(core_refusal)?;
    let composed = (|| {
        compose(
            Outgoing {
                from: own_from(account),
                to: parse_recipients(&req.to)?,
                cc: parse_recipients(&req.cc)?,
                bcc: parse_recipients(&req.bcc)?,
                subject: subject.clone(),
                text: req.text.clone(),
                signature: sig.as_ref().map(|s| parts(c, s)).transpose()?,
                reply: None,
                forward: Some(forward),
                attachments: files,
                lang,
            },
            now,
        )
    })()
    .map_err(core_refusal)?;
    let draft = NewDraft {
        account_id: account.id,
        folder_id: None,
        uid: None,
        message_id_header: composed.message_id_header.clone(),
        to: req.to.clone(),
        cc: req.cc.clone(),
        bcc: req.bcc.clone(),
        subject,
        text: req.text.clone(),
        signature_id: sig.map(|s| s.id),
        in_reply_to: None,
        forward_of: Some(req.message_id),
        forward_attachments: req.include_attachments,
        is_forward: true,
        mail_language: Some(lang),
    };
    Ok((composed, draft))
}

/// Recomposes a stored draft (drafts are kept as parts, not as raw mail). A forward draft
/// (`is_forward`) gets its forward block again and `files` (fetched by the caller; ignored
/// otherwise); `NotFound` when its original is gone, `TextPending`/`TextUnavailable` while
/// the original has no decoded text.
pub(crate) fn prepare_draft(
    c: &Connection,
    account: &Account,
    d: &Draft,
    files: Vec<FileAttachment>,
    now: i64,
) -> Result<Composed, ActionRefusal> {
    let (forward, attachments) = match (d.is_forward, d.forward_of) {
        (true, Some(m)) => {
            let o = lookup::original(c, m)
                .map_err(core_refusal)?
                .ok_or(ActionRefusal::NotFound)?;
            (Some(forward_context(c, m, o)?), files)
        }
        // A forward whose original was deleted (the reference was cleared).
        (true, None) => return Err(ActionRefusal::NotFound),
        (false, _) => (None, vec![]),
    };
    stored_draft(c, account, d, forward, attachments, now).map_err(core_refusal)
}

fn stored_draft(
    c: &Connection,
    account: &Account,
    d: &Draft,
    forward: Option<ForwardContext>,
    attachments: Vec<FileAttachment>,
    now: i64,
) -> crate::Result<Composed> {
    let sig = match d.signature_id {
        Some(id) => match signatures::get(c, id) {
            Ok(s) if s.account_id == account.id => Some(s),
            Ok(_) | Err(Error::NotFound) => None,
            Err(e) => return Err(e),
        },
        None => None,
    };
    let reply = match d.in_reply_to {
        Some(m) => reply_context(c, m)?,
        None => None,
    };
    let lang = stored_lang(d);
    compose(
        Outgoing {
            from: own_from(account),
            to: parse_recipients(&d.to)?,
            cc: parse_recipients(&d.cc)?,
            bcc: parse_recipients(&d.bcc)?,
            subject: d.subject.clone(),
            text: d.text.clone(),
            signature: sig.as_ref().map(|s| parts(c, s)).transpose()?,
            reply,
            forward,
            attachments,
            lang,
        },
        now,
    )
}
