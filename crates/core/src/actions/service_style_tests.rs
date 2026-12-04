//! save_style_guide: level 2, agent source, never over a hand-edited guide.

use super::*;
use crate::db::style_guides::{self, GuideSource};
use crate::style::Register;

impl Fx {
    fn guide(&self, register: Register) -> Option<style_guides::StyleGuide> {
        self.db
            .read(|c| style_guides::get(c, self.acc, register))
            .unwrap()
    }
}

#[tokio::test]
async fn save_style_guide_needs_level_2() {
    let f = fx();
    f.level(1);
    let r = f
        .svc
        .save_style_guide(f.acc, Register::Formal, "Text".into(), &f.g())
        .await;
    assert_eq!(r, Err(ActionRefusal::Permission { needed: 2, have: 1 }));
    assert!(f.guide(Register::Formal).is_none());
}

#[tokio::test]
async fn save_style_guide_saves_agent_source() {
    let f = fx();
    f.level(2);
    let o = f
        .svc
        .save_style_guide(
            f.acc,
            Register::Formal,
            "  Knapp und höflich.  ".into(),
            &f.g(),
        )
        .await
        .unwrap();
    assert_eq!(o.summary, UiMessage::new(Code::StyleSavedFormal));
    assert_eq!(
        o.result,
        json!({ "account_id": f.acc, "register": "formal" })
    );
    assert!(o.undo.is_none());
    assert_eq!((o.account_id, o.message_id), (f.acc, None));
    let g = f.guide(Register::Formal).unwrap();
    assert_eq!(g.text, "Knapp und höflich.");
    assert_eq!(g.source, GuideSource::Agent);
    assert!(!g.edited_by_user);
    assert_eq!((g.model, g.sample_count), (None, None));

    let o = f
        .svc
        .save_style_guide(f.acc, Register::Personal, "Locker.".into(), &f.g())
        .await
        .unwrap();
    assert_eq!(o.summary, UiMessage::new(Code::StyleSavedPersonal));
    assert_eq!(o.result["register"], json!("personal"));
}

#[tokio::test]
async fn save_style_guide_refuses_edited() {
    let f = fx();
    f.level(2);
    f.db.write(|c| style_guides::save_manual(c, f.acc, Register::Formal, "Von Hand", 1))
        .unwrap();
    let r = f
        .svc
        .save_style_guide(f.acc, Register::Formal, "Neu".into(), &f.g())
        .await;
    assert_eq!(r, Err(ActionRefusal::StyleGuideEditedByUser));
    assert_eq!(f.guide(Register::Formal).unwrap().text, "Von Hand");
}

#[tokio::test]
async fn save_style_guide_refuses_empty_and_too_long() {
    let f = fx();
    f.level(2);
    let r = f
        .svc
        .save_style_guide(f.acc, Register::Formal, " \n ".into(), &f.g())
        .await;
    assert_eq!(r, Err(ActionRefusal::StyleGuideEmpty));
    let r = f
        .svc
        .save_style_guide(f.acc, Register::Formal, "x".repeat(10_001), &f.g())
        .await;
    assert_eq!(r, Err(ActionRefusal::StyleGuideTooLong));
    assert!(f.guide(Register::Formal).is_none());
}

#[tokio::test]
async fn save_style_guide_tells_the_style_hook() {
    let f = fx();
    f.level(2);
    let seen = Arc::new(StdMutex::new(Vec::new()));
    let s = seen.clone();
    f.svc
        .set_style_hook(Arc::new(move |id| s.lock().unwrap().push(id)));
    f.svc
        .save_style_guide(f.acc, Register::Formal, "Knapp.".into(), &f.g())
        .await
        .unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![f.acc]);
}

#[tokio::test]
async fn the_style_hook_runs_after_the_account_lock_is_released() {
    let f = fx();
    f.level(2);
    let lock = f
        .svc
        .locks
        .lock()
        .unwrap()
        .entry(f.acc)
        .or_default()
        .clone();
    let free = Arc::new(StdMutex::new(Vec::new()));
    let s = free.clone();
    f.svc.set_style_hook(Arc::new(move |_| {
        s.lock().unwrap().push(lock.try_lock().is_ok());
    }));
    f.svc
        .save_style_guide(f.acc, Register::Formal, "Knapp.".into(), &f.g())
        .await
        .unwrap();
    assert_eq!(*free.lock().unwrap(), vec![true]);
}

#[tokio::test]
async fn a_refused_save_style_guide_does_not_tell_the_style_hook() {
    let f = fx();
    f.level(1);
    let seen = Arc::new(StdMutex::new(Vec::new()));
    let s = seen.clone();
    f.svc
        .set_style_hook(Arc::new(move |id| s.lock().unwrap().push(id)));
    let _ = f
        .svc
        .save_style_guide(f.acc, Register::Formal, "Knapp.".into(), &f.g())
        .await;
    assert!(seen.lock().unwrap().is_empty());
}
