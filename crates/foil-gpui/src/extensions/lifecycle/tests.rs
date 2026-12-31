use super::{
    Arc, Context, Development, Failure, FoilApp, HostError, Offer, Scope, ToolId, Trigger, Window,
    m,
};
use crate::{SessionMode, extensions::ExtensionStartup, tests::open_mode};
use foil_audio::{AudioEngine, ManualOutput};
use foil_extensions::policy::{Capability, Policy, Rule};
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext, test::TestWindowExt};
use std::fs;

struct Fixture {
    dir: tempfile::TempDir,
    handle: AnyWindowHandle,
    view: Entity<FoilApp>,
    _output: ManualOutput,
}

impl Fixture {
    async fn open(cx: &mut TestAppContext) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let startup = ExtensionStartup::load(
            Some(dir.path().join("config")),
            Some(&dir.path().join("extensions")),
            false,
        );
        cx.update(|cx| {
            crate::initialize(cx).unwrap();
            startup.install(cx);
        });
        let (engine, output) = AudioEngine::with_manual_output(48_000).unwrap();
        let (handle, view) =
            open_mode(cx, 1280., 800., SessionMode::ManualAudio(Box::new(engine))).await;
        let fixture = Self {
            dir,
            handle,
            view,
            _output: output,
        };
        fixture.update(cx, |app, w, cx| app.start_test_policy_watch(w, cx));
        fixture
    }

    fn update<R>(
        &self,
        cx: &mut TestAppContext,
        run: impl FnOnce(&mut FoilApp, &mut Window, &mut Context<FoilApp>) -> R,
    ) -> R {
        let result = cx
            .update_window(self.handle, |_, w, cx| {
                self.view.update(cx, |app, cx| run(app, w, cx))
            })
            .unwrap();
        cx.run_until_parked();
        result
    }

    fn folder(&self) -> Arc<Development> {
        let root = self.dir.path().join("tool");
        fs::create_dir_all(root.join("l10n")).unwrap();
        fs::write(root.join("foil-extension.json"),r#"{"id":"studio.transpose","name":"Test","version":"1.0.0","apiVersion":1,"main":"main.js","permissions":["selection.notes.read"],"contributes":{"commands":[{"id":"up","titleKey":"up"}]}}"#).unwrap();
        fs::write(root.join("l10n/en.json"), r#"{"up":"Up"}"#).unwrap();
        fs::write(
            root.join("main.js"),
            "export function activate(foil){foil.commands.register('up',()=>{})}",
        )
        .unwrap();
        Arc::new(Development::open(&root).unwrap())
    }

    fn registered(&self, cx: &mut TestAppContext) -> (Arc<Development>, ToolId) {
        let folder = self.folder();
        let initial = folder.snapshot().unwrap();
        let id = initial.package.id().clone();
        self.update(cx, |app, _, _| {
            let ticket = app
                .extensions
                .catalog
                .connect(folder.clone(), initial)
                .unwrap();
            app.extensions.lifecycle.tool(&id).folder = Some(folder.clone());
            app.extensions.catalog.activate(&ticket).unwrap();
        });
        (folder, id)
    }
}

#[gpui_kit::test]
async fn extension_registration_rejects_a_policy_changed_while_probing(cx: &mut TestAppContext) {
    let fixture = Fixture::open(cx).await;
    let (folder, id) = fixture.registered(cx);
    let original = folder.snapshot().unwrap();
    fs::write(
        folder.path().join("main.js"),
        "export function activate(foil){foil.commands.register('up',async()=>{})}",
    )
    .unwrap();
    let changed = folder.snapshot().unwrap();
    let ticket = fixture.update(cx, |app, _, _| {
        let Offer::NeedsConfirmation { generation } = app
            .extensions
            .catalog
            .offer(&id, folder.source(), Ok(changed), Trigger::Manual)
            .unwrap()
        else {
            panic!("expected confirmation")
        };
        app.extensions.catalog.confirm(&id, generation).unwrap()
    });
    let mut allow = Policy::default();
    allow.set(&Scope::All, Capability::ReadNotes, Some(Rule::Allow));
    fixture.update(cx, |app, w, cx| {
        app.extensions
            .policy_store
            .as_ref()
            .unwrap()
            .save(None, &allow)
            .unwrap();
        app.start_test_policy_watch(w, cx);
    });
    fixture.update(cx, |app, w, cx| {
        app.tool_checked(ticket, None, None, Ok(()), w, cx);
        assert_eq!(
            app.extensions.catalog.lease(&id).unwrap().digest(),
            original.digest
        );
        assert!(
            app.extensions
                .lifecycle
                .error(&id)
                .is_some_and(|notice| notice.is(m::RULES_CHANGED))
        );
    });
}

#[gpui_kit::test]
async fn extension_replaced_root_cannot_be_enabled_before_reopening(cx: &mut TestAppContext) {
    let fixture = Fixture::open(cx).await;
    let (folder, id) = fixture.registered(cx);
    fixture.update(cx, |app, w, cx| app.disable_tool(id.clone(), w, cx));
    fs::rename(folder.path(), fixture.dir.path().join("old")).unwrap();
    let replacement = fixture.folder();
    fixture.update(cx, |app, w, cx| {
        app.enable_tool(id.clone(), w, cx);
        assert!(app.extensions.catalog.lease(&id).is_err());
    });
    fixture.update(cx, |app, w, cx| {
        assert!(app.extensions.lifecycle.lost(&id));
        app.enable_tool(id.clone(), w, cx);
        assert!(app.extensions.catalog.lease(&id).is_err());
        app.remove_tool(id.clone(), w, cx);
        assert!(app.extensions.catalog.get(&id).is_none());
        assert!(replacement.snapshot().is_ok());
    });
}

#[gpui_kit::test]
async fn extension_rejected_update_stays_inactive_on_delayed_auto_event(cx: &mut TestAppContext) {
    let fixture = Fixture::open(cx).await;
    let (folder, id) = fixture.registered(cx);
    let before = folder.snapshot().unwrap();
    fs::write(
        folder.path().join("main.js"),
        "export function activate(foil){foil.commands.register('up',async()=>{})}",
    )
    .unwrap();
    let next = folder.snapshot().unwrap();
    fixture.update(cx, |app, w, cx| {
        app.apply_reading(
            &id,
            folder.source(),
            Ok(next.clone()),
            Trigger::Manual,
            w,
            cx,
        )
    });
    fixture.update(cx, |app, window, cx| app.open_preferences(None, window, cx));
    for button in [
        "settings-extensions",
        "extension-tool-review-update-studio.transpose",
        "extensions-cancel",
    ] {
        cx.update_window(fixture.handle, |_, w, cx| {
            w.render_frame(cx);
            w.click(button, cx)
        })
        .unwrap();
        cx.run_until_parked();
    }
    fixture.update(cx, |app, w, cx| {
        app.apply_reading(&id, folder.source(), Ok(next), Trigger::Auto, w, cx);
        assert!(app.extensions.lifecycle.pending(&id).is_none());
        assert_eq!(
            app.extensions.catalog.lease(&id).unwrap().digest(),
            before.digest
        );
    });
}

#[gpui_kit::test]
async fn extension_first_failure_releases_unreachable_candidate(cx: &mut TestAppContext) {
    let fixture = Fixture::open(cx).await;
    let folder = fixture.folder();
    let snapshot = folder.snapshot().unwrap();
    fixture.update(cx, |app, _, cx| {
        let ticket = app
            .extensions
            .catalog
            .connect(folder.clone(), snapshot)
            .unwrap();
        app.extensions.lifecycle.tool(&ticket.tool).folder = Some(folder);
        app.check_failed(&ticket, Failure::Probe(HostError::Protocol), None, cx);
        assert!(app.extensions.notice.is_some());
        assert!(!app.extensions.lifecycle.tools.contains_key(&ticket.tool));
        assert!(app.extensions.catalog.get(&ticket.tool).is_none());
    });
}
