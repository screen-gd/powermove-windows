//! How a project reaches a window from outside an editor: Finder, a drop on
//! the Dock icon, `open`, `powermove://` links (pm-services `entrypoints`) and
//! Project Library ▸ Open in New Window.
//!
//! A project that is already open brings its window forward. Otherwise the
//! project opens in the frontmost editor when that window is empty, and in a
//! new window when it isn't: windows own their projects, so an open from
//! Finder never replaces the one a person is working in.
#[cfg(windows)]
use crate::gpui_macos_win as gpui_macos;
use crate::session::Controller;
use gpui::*;
use pm_kernel::session::ShellReply;
use pm_services::entrypoints::{AuthLink, EntryHook, EntryQueue};
use std::{collections::VecDeque, path::PathBuf};

/// What a new editor window opens instead of restoring its last project.
pub enum Pending {
    File(PathBuf),
    /// A received project keeps its underlying file through the window change.
    ReceivedFile(PathBuf, gpui_macos::ReceivedDrop),
    /// A project in the library, by id (a copy offered from its file's window).
    Library(String),
    /// A project an agent opened while its window showed another: already
    /// open in the kernel, this window shows it.
    Session(pm_kernel::session::SessionHandle),
    /// A project the Project Library's worker already opened.
    Adopt {
        reply: Box<ShellReply>,
        name: String,
        file: Option<PathBuf>,
        created: bool,
    },
}

#[derive(Default)]
struct Entries {
    queue: EntryQueue,
    /// Set once the first editor window exists (first-launch copy is done).
    ready: bool,
    next_window: VecDeque<Pending>,
    editors: Vec<(WeakEntity<Controller>, AnyWindowHandle)>,
}
impl Global for Entries {}

/// URLs from LaunchServices. Files queue until the library is attached.
pub fn receive(urls: Vec<String>, cx: &mut App) {
    for raw in urls {
        #[cfg(debug_assertions)]
        if let Some(state) = raw.strip_prefix("powermove://review/billing/") {
            crate::cloud::review_billing(state, cx);
            continue;
        }
        // Back from Stripe Checkout or the Portal (the billing return page).
        if let Some(status) = crate::cloud::billing_return(&raw) {
            if status == "success" {
                prefer_aero(cx);
            }
            crate::cloud::billing_returned(status, cx);
            continue;
        }
        // Back from Google: taken at once, even before the first editor window
        // exists. Onboarding's account step waits for it with only the Welcome
        // window open, and the queue below drains only once an editor is up.
        if raw.starts_with("powermove://auth")
            && let Ok(link) = AuthLink::parse(&raw)
        {
            if !crate::cloud::receive_link(link.state(), link.token(), cx) {
                crate::error_log::shared(cx)
                    .borrow_mut()
                    .push("Open", "Ignored a sign-in link: no sign-in is waiting.");
            }
            continue;
        }
        // Development builds: on-screen reviews reach a menu command without
        // pressing a menu item (which could bring the app forward);
        // `review/command/<name>/<arg>/…` passes string arguments.
        #[cfg(debug_assertions)]
        if let Some(command) = raw.strip_prefix("powermove://review/command/") {
            pm_shell::send_menu_command(command);
            continue;
        }
        // `review/filedrop/<x,y;x,y;…>/<paths>`: files dragged in from
        // Finder along a pointer path and dropped at its last point, as
        // macOS delivers them (`FileDropEvent`), through the window's own
        // hit testing (the drop as the release GPUI makes of Submit, never
        // activating the app). `review/pointer/<x,y;x,y;…>`: a press at the first
        // point, moves along the path, a release at the last (an in-app
        // drag). Window points; one frame between steps.
        #[cfg(debug_assertions)]
        if let Some(rest) = raw.strip_prefix("powermove://review/filedrop/") {
            if let Some((points, paths)) = rest.split_once('/') {
                let paths: Vec<PathBuf> =
                    url::form_urlencoded::parse(format!("x={paths}").as_bytes())
                        .next()
                        .map(|(_, v)| v.lines().map(PathBuf::from).collect())
                        .unwrap_or_default();
                review_input(review_points(points), Some(paths), cx);
            }
            continue;
        }
        // `review/key/<keystroke>`: one key pressed and let go in the
        // editor window (`space`, `escape`, `right`), where it has focus.
        #[cfg(debug_assertions)]
        if let Some(key) = raw.strip_prefix("powermove://review/key/") {
            review_key(key, cx);
            continue;
        }
        // `review/toolmenu/<segment>`: a toolbar tool segment's variants
        // menu (0 Select, 2 Shape), as a press on its chevron opens it.
        #[cfg(debug_assertions)]
        if let Some(segment) = raw.strip_prefix("powermove://review/toolmenu/") {
            if let Ok(segment) = segment.parse::<isize>() {
                for controller in editors(cx) {
                    controller.read(cx).host.borrow().review_tool_menu(segment);
                }
            }
            continue;
        }
        #[cfg(debug_assertions)]
        if let Some(points) = raw.strip_prefix("powermove://review/pointer/") {
            review_input(review_points(points), None, cx);
            continue;
        }
        // `review/scroll/<built-in window>/<points>`: a sheet taller than
        // its window, scrolled down by that much (a window in the background
        // gets no wheel events, so reviews reach its lower rows here).
        #[cfg(debug_assertions)]
        if let Some(rest) = raw.strip_prefix("powermove://review/scroll/") {
            if let Some((panel, by)) = rest.split_once('/')
                && let Ok(by) = by.parse::<f32>()
            {
                for controller in editors(cx) {
                    if let Some(view) = controller.read(cx).builtins.views.get(panel).cloned() {
                        view.update(cx, |v, cx| v.review_scroll_by(by, cx));
                    }
                }
            }
            continue;
        }
        // `review/row/<n>` puts the pointer on row n's name, `review/row/<n>/<seconds>`
        // on its bar, `review/row/none` takes it off: a background review
        // cannot hover the window.
        #[cfg(debug_assertions)]
        if let Some(rest) = raw.strip_prefix("powermove://review/row/") {
            let mut parts = rest.split('/');
            let row = parts.next().and_then(|r| r.parse::<usize>().ok());
            let seconds = parts.next().and_then(|t| t.parse::<f64>().ok());
            for controller in editors(cx) {
                if let Some(timeline) = controller.read(cx).builtins.timeline.clone() {
                    timeline.update(cx, |t, cx| t.review_row(row.map(|r| (r, seconds)), cx));
                }
            }
            continue;
        }
        #[cfg(all(debug_assertions, windows))]
        if raw == "powermove://review/keychain" {
            crate::cloud::review_keychain();
            continue;
        }
        // `review/colour` opens the floating picker (choose), `review/sampler`
        // the fullscreen loupe; each prints its channel result on stderr.
        // `review/fonts` lists the DirectWrite families the picker would show.
        #[cfg(all(debug_assertions, windows))]
        if raw == "powermove://review/colour" {
            cx.spawn(async move |_| {
                let pick = crate::colour_panel::choose(None, None).recv().await;
                eprintln!("review: colour choose: {pick:?}");
            })
            .detach();
            continue;
        }
        #[cfg(all(debug_assertions, windows))]
        if raw == "powermove://review/sampler" {
            cx.spawn(async move |_| {
                let pick = crate::colour_panel::sample().recv().await;
                eprintln!("review: sampler pick: {pick:?}");
            })
            .detach();
            continue;
        }
        // `review/type/<text>` queues text for whichever field has the
        // keyboard, through the same insert path as real input.
        #[cfg(all(debug_assertions, windows))]
        if let Some(text) = raw.strip_prefix("powermove://review/type/") {
            pm_shell::typing::push_typed(text);
            eprintln!("review: typed queued");
            continue;
        }
        // `review/quicklook/<path>` previews that file, to check the guest
        // card and its Space/Escape close without a panel selection.
        #[cfg(all(debug_assertions, windows))]
        if let Some(path) = raw.strip_prefix("powermove://review/quicklook/") {
            let path = std::path::PathBuf::from(path);
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Preview".into());
            crate::quick_look::show_at(vec![(path, name)], 0);
            eprintln!("review: quicklook shown");
            continue;
        }
        // `review/toast` shows a system notification directly, to check
        // whether toasts deliver unpackaged (AUMID set by `install`).
        #[cfg(all(debug_assertions, windows))]
        if raw == "powermove://review/toast" {
            cx.show_system_notification(gpui::SystemNotification {
                tag: "review".into(),
                title: "Export complete".into(),
                body: "review toast".into(),
                actions: vec![],
            });
            eprintln!("review: toast shown");
            continue;
        }
        // `review/visual` opens the WebView2 reply viewer with a test
        // document, to check the window and its lockdown without an agent.
        #[cfg(all(debug_assertions, windows))]
        if raw == "powermove://review/visual" {
            let document = concat!(
                "<!doctype html><body style='margin:0;background:#1e2430;",
                "display:grid;place-items:center;height:100vh'>",
                "<div style='width:120px;height:80px;border-radius:12px;",
                "background:#4f8cff'></div></body>"
            );
            match pm_compat_host::visual_win::show(None, "review", "Review visual", document, 320.) {
                Ok(()) => eprintln!("review: visual shown"),
                Err(message) => eprintln!("review: visual failed: {message}"),
            }
            continue;
        }
        // `review/ext` injects synthetic extension chrome — one toolbar item
        // per zone, a hidden mod on the panels button, add-menu rows — so
        // the band can be checked without an installed extension.
        #[cfg(all(debug_assertions, windows))]
        if raw == "powermove://review/ext" {
            use pm_shell::host_model::{
                ExtensionAddMenuItem, ExtensionToolbarItem, ExtensionToolbarMod,
            };
            let mk = |id: &str, label: &str, zone: &str| ExtensionToolbarItem {
                id: id.into(),
                label: label.into(),
                icon: None,
                tooltip: format!("{label} item"),
                active: false,
                badge: None,
                command: "undo".into(),
                zone: zone.into(),
                order: 0,
                variant: String::new(),
                disabled: false,
                menu: vec![],
                group: None,
                state_key: None,
            };
            for window in cx.windows() {
                window
                    .update(cx, |_, window, _| {
                        if let Some(host) = pm_shell::host_for_window(window) {
                            let mut h = host.borrow_mut();
                            h.set_extension_toolbar(&[
                                mk("lead", "Lead", "extToolbarLeading"),
                                mk("cent", "Center", "extToolbarCenter"),
                                mk("aft", "After", "extToolbar"),
                                mk("trail", "Trail", "extToolbarTrailing"),
                            ]);
                            h.set_extension_toolbar_mods(&[ExtensionToolbarMod {
                                target: "panelLibrary".into(),
                                hidden: Some(true),
                                ..Default::default()
                            }]);
                            h.set_extension_add_items(&[ExtensionAddMenuItem {
                                id: "ext-shape".into(),
                                label: "Ext Shape".into(),
                                icon: None,
                                section: Some("My Extension".into()),
                                tooltip: None,
                                command: "undo".into(),
                            }]);
                            window.refresh();
                        }
                    })
                    .ok();
            }
            eprintln!("review: ext injected");
            continue;
        }
        // `review/dom` builds a WebView2 extension document, then polls it:
        // a DOM read must round-trip over the script bridge, and a fetch to
        // an external origin must be refused by the page's CSP.
        #[cfg(all(debug_assertions, windows))]
        if raw == "powermove://review/dom" {
            use pm_compat_host::{
                HostEvent, MacDomHost, StoreDataStores, SyncHandler, Trust,
            };
            struct ReviewHandler;
            impl SyncHandler for ReviewHandler {
                fn event(&self, _event: HostEvent) {}
                fn remote_dom(&self, _payload: serde_json::Value) -> pm_compat_host::Result<()> {
                    Ok(())
                }
            }
            thread_local! {
                static REVIEW_DOM: std::cell::RefCell<Option<MacDomHost>> =
                    const { std::cell::RefCell::new(None) };
            }
            let mut stores = StoreDataStores::default();
            let trust = Trust::Store {
                extension: "review".into(),
                permissions: Default::default(),
            };
            match MacDomHost::new_remote_dom(
                (),
                trust,
                std::rc::Rc::new(ReviewHandler),
                &mut stores,
                "",
            ) {
                Ok(host) => {
                    REVIEW_DOM.with(|h| *h.borrow_mut() = Some(host));
                    cx.spawn(async move |cx| {
                        let mut phase = 0;
                        let mut ticket = None;
                        for _ in 0..60 {
                            cx.background_executor()
                                .timer(std::time::Duration::from_millis(200))
                                .await;
                            // 0: still loading/in flight, 1: step passed, 2: done
                            let state = cx.update(|_| {
                                REVIEW_DOM.with(|h| {
                                    let h = h.borrow();
                                    let Some(host) = h.as_ref() else {
                                        return 2;
                                    };
                                    if ticket.is_none() {
                                        let source = match phase {
                                            0 => "JSON.stringify(document.readyState+'|'+location.href+'|'+(typeof PM_HOST_CONFIG))",
                                            1 => "(()=>{try{const r=new XMLHttpRequest();r.open('GET',PM_HOST_CONFIG.base+'call?q='+encodeURIComponent(JSON.stringify({kind:'noop',panel:0,payload:{origin:location.origin},generation:PM_HOST_CONFIG.generation})),false);r.send();return JSON.stringify('xhr:'+r.status+' '+r.responseText)}catch(e){return JSON.stringify('xhr-err:'+e)}})()",
                                            _ => "(()=>{try{const r=new XMLHttpRequest();r.open('GET','https://example.com/',false);r.send();return JSON.stringify('ext:'+r.status)}catch(e){return JSON.stringify('ext-blocked:'+e)}})()",
                                        };
                                        ticket = Some(host.review_eval(source));
                                    }
                                    match ticket.as_ref().unwrap().try_take() {
                                        Some(Ok(result)) => {
                                            eprintln!("review: dom phase {phase}: {result:?}");
                                            1
                                        }
                                        Some(Err(e)) => {
                                            eprintln!("review: dom phase {phase} err: {e}");
                                            // Dead ticket (e.g. `web` still
                                            // absent): re-issue next poll.
                                            3
                                        }
                                        None => 0,
                                    }
                                })
                            });
                            match state {
                                2 => return,
                                3 => ticket = None,
                                1 => {
                                    ticket = None;
                                    phase += 1;
                                    if phase > 2 {
                                        return;
                                    }
                                }
                                _ => {}
                            }
                        }
                        eprintln!("review: dom never ready");
                    })
                    .detach();
                }
                Err(e) => eprintln!("review: dom failed: {e}"),
            }
            continue;
        }
        // `review/lab` rasterizes one contact-sheet label through the GDI
        // text path and writes it next to the log: white Segoe UI text must
        // land in the top half and the score in the bottom right.
        #[cfg(all(debug_assertions, windows))]
        if raw == "powermove://review/lab" {
            match crate::effect_lab::paint_label(160, 44, "3 · amount 32", Some("0.98")) {
                Ok((pixels, label)) => {
                    let lit = |y0: u32, y1: u32| {
                        pixels
                            .chunks_exact(160 * 4)
                            .skip(y0 as usize)
                            .take((y1 - y0) as usize)
                            .flatten()
                            .step_by(4)
                            .filter(|r| **r > 100)
                            .count()
                    };
                    let path = std::env::temp_dir().join("pm-lab-label.png");
                    let wrote = crate::mcp_services::png(&pixels, 160, 44)
                        .map(|png| std::fs::write(&path, png).is_ok());
                    eprintln!(
                        "review: lab '{label}' title-lit={} score-lit={} wrote={wrote:?} {path:?}",
                        lit(0, 22),
                        lit(22, 44),
                    );
                }
                Err(e) => eprintln!("review: lab failed: {e}"),
            }
            continue;
        }
        #[cfg(all(debug_assertions, windows))]
        if raw == "powermove://review/fonts" {
            let families = crate::colour_panel::font_families();
            eprintln!("review: fonts: {} families; first: {:?}", families.len(), families.iter().take(8).collect::<Vec<_>>());
            continue;
        }
        // `review/chooser` opens the agent chooser card with a fabricated
        // model spec, to check its layout without an agent session.
        #[cfg(all(debug_assertions, windows))]
        if raw == "powermove://review/chooser" {
            use pm_shell::host_model::{Menu, Part, Row, Spec};
            let spec = Spec {
                menu: Menu::Models,
                placeholder: "Search models".into(),
                usage: vec![
                    ("Plan".into(), "Pro".into()),
                    ("Session credits".into(), "1,240".into()),
                ],
                rows: vec![
                    Row { part: Some(Part::Harness), label: "Claude".into(), icon: Some("sparkles".into()), checked: true, ..Default::default() },
                    Row { part: Some(Part::Add), label: "Add a provider…".into(), ..Default::default() },
                    Row { part: Some(Part::Heading), label: "Claude".into(), ..Default::default() },
                    Row { part: Some(Part::Model), label: "Sonnet 4.6".into(), detail: "default".into(), checked: true, ..Default::default() },
                    Row { part: Some(Part::Model), label: "Opus 4.6".into(), detail: "largest".into(), ..Default::default() },
                    Row { part: Some(Part::Model), label: "Haiku 4.5".into(), detail: "fastest".into(), ..Default::default() },
                ],
            };
            if let Some(host) = pm_shell::any_host() {
                let anchor = pm_shell::layout::Rect { x: 40., y: 120., w: 160., h: 30. };
                host.borrow_mut().open_chooser(None, anchor, spec, None);
                eprintln!("review: chooser opened");
            }
            continue;
        }
        #[cfg(debug_assertions)]
        if let Some(rest) = raw.strip_prefix("powermove://review/skim/") {
            let editors = cx.default_global::<Entries>().editors.clone();
            if let Some((editor, _)) = editors.first() {
                crate::skimming::review_sweep(editor.clone(), rest, cx);
            }
            continue;
        }
        // `review/cloud-code/<email>` sends a sign-in code, and
        // `review/cloud-code/<email>/<code>` checks it: the sign-in sheet's
        // two Continue steps (`cloud::send_code`, `cloud::verify_code`), for
        // a background review that can't type into the sheet.
        #[cfg(debug_assertions)]
        if let Some(rest) = raw.strip_prefix("powermove://review/cloud-code/") {
            let decode = |s: &str| {
                url::form_urlencoded::parse(format!("x={s}").as_bytes())
                    .next()
                    .map(|(_, v)| v.into_owned())
                    .unwrap_or_default()
            };
            match rest.split_once('/') {
                Some((email, code)) => {
                    crate::cloud::verify_code(decode(email), decode(code), cx, |result, _| {
                        eprintln!("review: verify code: {:?}", result.map(|_| ()));
                    })
                }
                None => crate::cloud::send_code(decode(rest), cx, |result, _| {
                    eprintln!("review: send code: {result:?}");
                }),
            }
            continue;
        }
        // `review/account-menu/<label>`: Home's account menu item, as its
        // NSMenu callback runs it (no menu item is pressed).
        #[cfg(debug_assertions)]
        if let Some(label) = raw.strip_prefix("powermove://review/account-menu/") {
            let label = url::form_urlencoded::parse(format!("x={label}").as_bytes())
                .next()
                .map(|(_, v)| v.into_owned())
                .unwrap_or_default();
            let editors = editors(cx);
            let library = editors
                .iter()
                .find(|e| e.read(cx).home_visible)
                .or(editors.first())
                .and_then(|e| e.read(cx).library.clone());
            if let Some(library) = library {
                library.update(cx, |v, cx| v.review_account_menu(&label, cx));
            }
            continue;
        }
        #[cfg(debug_assertions)]
        if let Some(rest) = raw.strip_prefix("powermove://review/library-row/") {
            review_library_row(rest, cx);
            continue;
        }
        // `review/viewer/<View menu title>`: the viewer's render actions.
        #[cfg(debug_assertions)]
        if let Some(title) = raw.strip_prefix("powermove://review/viewer/") {
            let title = url::form_urlencoded::parse(format!("x={title}").as_bytes())
                .next()
                .map(|(_, v)| v.into_owned())
                .unwrap_or_default();
            let editors = cx.default_global::<Entries>().editors.clone();
            if let Some(action) = crate::viewer2::review_action(&title)
                && let Some(editor) = editors.into_iter().find_map(|(e, _)| e.upgrade())
            {
                editor.update(cx, |v, cx| v.viewer_action(action, cx));
            }
            continue;
        }
        // `review/hit/<x,y>/<file>`: the view AppKit finds at a window point
        // (top-left origin, points) and its registered drag ancestors.
        #[cfg(debug_assertions)]
        if let Some(rest) = raw.strip_prefix("powermove://review/hit/") {
            if let Some((at, file)) = rest.split_once('/') {
                let file = url::form_urlencoded::parse(format!("x={file}").as_bytes())
                    .next()
                    .map(|(_, v)| v.into_owned())
                    .unwrap_or_default();
                let _ = std::fs::write(file, review_hit(at));
            }
            continue;
        }
        // `review/thumbs/<file>`: the Project grid's thumbnail state.
        #[cfg(debug_assertions)]
        if let Some(file) = raw.strip_prefix("powermove://review/thumbs/") {
            let file = url::form_urlencoded::parse(format!("x={file}").as_bytes())
                .next()
                .map(|(_, v)| v.into_owned())
                .unwrap_or_default();
            let mut out = String::new();
            for controller in editors(cx) {
                let c = controller.read(cx);
                out.push_str(&format!(
                    "{} published={} originals={}\n",
                    c.thumbs.report(),
                    c.published.is_some(),
                    c.media_base.originals.len()
                ));
            }
            let _ = std::fs::write(file, out);
            continue;
        }
        // `review/dragtypes/<file>`: every view of every window that is
        // registered for drags (AppKit's candidates for a drop), written
        // to `file`: its class, frame in the window, whether hidden, types.
        #[cfg(debug_assertions)]
        if let Some(file) = raw.strip_prefix("powermove://review/dragtypes/") {
            let file = url::form_urlencoded::parse(format!("x={file}").as_bytes())
                .next()
                .map(|(_, v)| v.into_owned())
                .unwrap_or_default();
            let _ = std::fs::write(file, review_drag_types());
            continue;
        }
        #[cfg(debug_assertions)]
        if let Some(rest) = raw.strip_prefix("powermove://review/files/") {
            review_files(rest, cx);
            continue;
        }
        let failure = admit(&mut cx.default_global::<Entries>().queue, &raw);
        if let Some(text) = failure {
            crate::error_log::shared(cx).borrow_mut().push("Open", text);
        }
    }
    drain(cx);
}

#[cfg(all(debug_assertions, target_os = "macos"))]
fn review_hit(at: &str) -> String {
    use objc2_app_kit::NSApplication;
    let Some((x, y)) = at
        .split_once(',')
        .and_then(|(x, y)| Some((x.parse::<f64>().ok()?, y.parse::<f64>().ok()?)))
    else {
        return "bad point".into();
    };
    let mtm = objc2::MainThreadMarker::new().expect("main thread");
    let mut out = String::new();
    for window in NSApplication::sharedApplication(mtm).windows().iter() {
        if !window.isVisible() {
            continue;
        }
        let Some(content) = window.contentView() else {
            continue;
        };
        let Some(frame) = (unsafe { content.superview() }) else {
            continue;
        };
        let height = frame.bounds().size.height;
        let point = objc2_foundation::NSPoint::new(x, height - y);
        let mut view = frame.hitTest(point);
        out.push_str(&format!("window {:?}\n", window.title().to_string()));
        while let Some(v) = view {
            out.push_str(&format!(
                "  {} drag-types={}\n",
                v.class().name().to_string_lossy(),
                v.registeredDraggedTypes().count()
            ));
            view = unsafe { v.superview() };
        }
    }
    out
}

#[cfg(all(debug_assertions, target_os = "macos"))]
fn review_drag_types() -> String {
    use objc2_app_kit::{NSApplication, NSView};
    fn walk(view: &NSView, depth: usize, out: &mut String) {
        let types = view.registeredDraggedTypes();
        if types.count() > 0 {
            let frame = view.convertRect_toView(view.bounds(), None);
            let names: Vec<String> = types.iter().map(|t| t.to_string()).collect();
            out.push_str(&format!(
                "{:depth$}{} frame=({:.0},{:.0} {:.0}x{:.0}) hidden={} types={}\n",
                "",
                view.class().name().to_string_lossy(),
                frame.origin.x,
                frame.origin.y,
                frame.size.width,
                frame.size.height,
                view.isHiddenOrHasHiddenAncestor(),
                names.join(","),
            ));
        }
        for child in view.subviews().iter() {
            walk(&child, depth + 1, out);
        }
    }
    let mtm = objc2::MainThreadMarker::new().expect("main thread");
    let mut out = String::new();
    for window in NSApplication::sharedApplication(mtm).windows().iter() {
        out.push_str(&format!(
            "window {:?} visible={}\n",
            window.title().to_string(),
            window.isVisible()
        ));
        if let Some(root) = window.contentView().and_then(|v| unsafe { v.superview() }) {
            walk(&root, 1, &mut out);
        }
    }
    out
}
#[cfg(all(debug_assertions, windows))]
fn review_hit(_at: &str) -> String {
    pm_shell::pending("review hit");
    "unavailable".into()
}
#[cfg(all(debug_assertions, windows))]
fn review_drag_types() -> String {
    pm_shell::pending("review drag types");
    "unavailable".into()
}

/// `<project name>/<context-menu label>`, percent-encoded, on Home.
#[cfg(debug_assertions)]
fn review_library_row(rest: &str, cx: &mut App) {
    let decode = |s: &str| {
        url::form_urlencoded::parse(format!("x={s}").as_bytes())
            .next()
            .map(|(_, v)| v.into_owned())
            .unwrap_or_default()
    };
    let Some((name, label)) = rest.split_once('/').map(|(n, l)| (decode(n), decode(l))) else {
        return;
    };
    // The window showing Home, else any window with one.
    let editors = editors(cx);
    let target = editors
        .iter()
        .find(|e| e.read(cx).home_visible)
        .or(editors.first())
        .and_then(|e| e.read(cx).library.clone());
    if let Some(library) = target {
        library.update(cx, |v, cx| v.review_row_menu(&name, &label, cx));
    }
}

/// `<drop|sequence|figma|answer|pasteboard>/<paths>`, percent-encoded and newline-separated,
/// on the first editor: what a Finder drop on the window, or the open panel of
/// File ▸ Import Image Sequence…, hands over; `answer` is what the next open
/// panel (Import, Locate File…) returns. The system open panel takes no
/// background input, so reviews choose files here.
#[cfg(debug_assertions)]
fn review_files(rest: &str, cx: &mut App) {
    let Some((route, paths)) = rest.split_once('/') else {
        return;
    };
    let paths: Vec<PathBuf> = url::form_urlencoded::parse(format!("x={paths}").as_bytes())
        .next()
        .map(|(_, v)| v.lines().map(PathBuf::from).collect())
        .unwrap_or_default();
    if route == "answer" {
        crate::platform::answer_next_open_panel(paths);
        return;
    }
    // Paste reads the pasteboard named here (none: the general one again).
    if route == "pasteboard" {
        let name = paths.first().map(|p| p.to_string_lossy().into_owned());
        crate::platform::review_pasteboard(name.filter(|n| !n.is_empty()));
        return;
    }
    let route = route.to_owned();
    let editors = cx.default_global::<Entries>().editors.clone();
    if let Some(editor) = editors.into_iter().find_map(|(e, _)| e.upgrade()) {
        editor.update(cx, |v, cx| match route.as_str() {
            "drop" => v.import_dropped(paths, cx),
            "sequence" => {
                let at = Some((v.time(), None));
                v.choose_sequence(paths, None, true, at, None, cx)
            }
            // What Paste reads from the pasteboard, from a file: reviews
            // never overwrite the person's clipboard.
            "figma" => {
                if let Some(html) = paths.first().and_then(|p| std::fs::read_to_string(p).ok()) {
                    v.paste_figma_html(html, None, cx);
                }
            }
            _ => {}
        });
    }
}

/// Queues one URL; the Error Log line when it can't be opened.
fn admit(queue: &mut EntryQueue, raw: &str) -> Option<&'static str> {
    match url::Url::parse(raw) {
        Ok(url) if url.scheme() == "file" => match url.to_file_path() {
            Ok(path) => queue
                .push_file(path)
                .err()
                .map(|_| "Powermove opens Powermove projects (.pmv files)."),
            Err(()) => Some("That file couldn’t be opened."),
        },
        // Never log the link itself: a sign-in link carries a token.
        _ => queue
            .push_link(raw)
            .err()
            .map(|_| "Ignored a powermove:// link that is not a sign-in."),
    }
}

/// Called for every editor window the app creates.
pub fn register(controller: &Entity<Controller>, window: AnyWindowHandle, cx: &mut App) {
    let entries = cx.default_global::<Entries>();
    entries
        .editors
        .retain(|(editor, _)| editor.upgrade().is_some());
    entries.editors.push((controller.downgrade(), window));
    if !entries.ready {
        entries.ready = true;
        cx.defer(|cx| {
            let packaged = crate::platform::bundle_id().as_deref()
                == Some(crate::updates::PRODUCTION_ID);
            let _ = EntryQueue::register(packaged, false, &mut Hook { cx });
            drain(cx);
        });
    }
}

/// The editor in the window with this id, if it is still open.
pub fn editor(window: u64, cx: &App) -> Option<Entity<Controller>> {
    cx.try_global::<Entries>()?
        .editors
        .iter()
        .find(|(_, w)| w.window_id().as_u64() == window)
        .and_then(|(e, _)| e.upgrade())
}

/// Every editor window's controller that is still open.
pub fn editors(cx: &App) -> Vec<Entity<Controller>> {
    cx.try_global::<Entries>()
        .map(|e| e.editors.iter().filter_map(|(e, _)| e.upgrade()).collect())
        .unwrap_or_default()
}

/// Every open editor's controller with its window.
pub fn editor_windows(cx: &App) -> Vec<(Entity<Controller>, AnyWindowHandle)> {
    cx.try_global::<Entries>()
        .map(|e| {
            e.editors
                .iter()
                .filter_map(|(e, w)| Some((e.upgrade()?, *w)))
                .collect()
        })
        .unwrap_or_default()
}

/// The new window's opening, taken once by the window factory.
pub fn take_for_new_window(cx: &mut App) -> Option<Pending> {
    cx.default_global::<Entries>().next_window.pop_front()
}

pub fn open_in_new_window(pending: Pending, cx: &mut App) {
    cx.default_global::<Entries>()
        .next_window
        .push_back(pending);
    // Not inside the caller's entity update: the factory updates new entities.
    cx.defer(pm_shell::open_editor);
}

/// Tabs mode: a project opened as a tab of `leader`'s window, in a window of
/// its own joined to that window's tabs (`Controller::replace_project`).
pub fn open_in_new_tab(pending: Pending, leader: u64, cx: &mut App) {
    cx.default_global::<Entries>()
        .next_window
        .push_back(pending);
    cx.defer(move |cx| pm_shell::open_editor_tab(cx, leader));
}

fn drain(cx: &mut App) {
    if !cx.default_global::<Entries>().ready {
        return;
    }
    let mut queue = std::mem::take(&mut cx.global_mut::<Entries>().queue);
    // The hook never fails: an open reports its own failure (S004 alert and
    // Error Log row) in the window it was given.
    let _ = queue.drain(&mut Hook { cx });
    cx.global_mut::<Entries>().queue = queue;
}

struct Hook<'a> {
    cx: &'a mut App,
}
impl EntryHook for Hook<'_> {
    /// The Powermove Cloud sign-in waiting in its browser step takes it; a
    /// link nothing waits for is ignored, as v1.2.0 does, with a log line.
    fn auth(&mut self, link: &AuthLink) -> pm_services::Result<()> {
        if !crate::cloud::receive_link(link.state(), link.token(), self.cx) {
            crate::error_log::shared(self.cx)
                .borrow_mut()
                .push("Open", "Ignored a sign-in link: no sign-in is waiting.");
        }
        Ok(())
    }
    fn open_project(&mut self, path: &std::path::Path) -> pm_services::Result<()> {
        let cx = &mut *self.cx;
        let id = crate::session::stable_id(path);
        let editors = cx.global::<Entries>().editors.clone();
        let live: Vec<_> = editors
            .iter()
            .filter_map(|(editor, window)| Some((editor.upgrade()?, *window)))
            .collect();
        // Already open: that window comes forward (only if the app is active).
        if let Some((editor, _)) = live
            .iter()
            .find(|(e, _)| e.read(cx).session.as_ref().is_some_and(|s| s.project == id))
        {
            gpui_macos::child_window::raise_if_active(&editor.read(cx).host.borrow().window);
            return Ok(());
        }
        let active = cx.active_window();
        let empty = |e: &Entity<Controller>, cx: &App| {
            let v = e.read(cx);
            v.session.is_none() && !v.opening
        };
        let target = live
            .iter()
            .filter(|(e, _)| empty(e, cx))
            .min_by_key(|(_, w)| Some(*w) != active)
            .map(|(e, _)| e.clone());
        // One project per window: with no empty window the front one's
        // project gives way (asking about unsaved work first).
        let target = target.or_else(|| {
            live.iter()
                .find(|(_, w)| Some(*w) == active)
                .map(|(e, _)| e.clone())
        });
        match target {
            Some(editor) => {
                let path = path.to_path_buf();
                editor.update(cx, |v, cx| v.open_file(path, cx));
            }
            None => open_in_new_window(Pending::File(path.to_path_buf()), cx),
        }
        Ok(())
    }
    /// Only the shipped bundle claims `powermove://`, as v1.2.0's packaged app
    /// does. Development and beta bundles never touch LaunchServices defaults.
    fn register_associations(&mut self, _extension: &str, scheme: &str) -> pm_services::Result<()> {
        self.cx.register_url_scheme(scheme).detach();
        Ok(())
    }
}

#[cfg(debug_assertions)]
fn review_points(text: &str) -> Vec<Point<Pixels>> {
    text.split(';')
        .filter_map(|p| {
            let (x, y) = p.split_once(',')?;
            Some(point(px(x.parse().ok()?), px(y.parse().ok()?)))
        })
        .collect()
}

/// The steps of a review pointer path (module notes on `review/filedrop`
/// and `review/pointer`): a file drop when `paths` is given, else a press,
/// moves and a release.
#[cfg(debug_assertions)]
fn review_steps(points: &[Point<Pixels>], paths: Option<Vec<PathBuf>>) -> Vec<PlatformInput> {
    let (Some(&first), Some(&last)) = (points.first(), points.last()) else {
        return vec![];
    };
    let moves = |pressed| {
        points.iter().map(move |&position| {
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: pressed,
                modifiers: Modifiers::default(),
            })
        })
    };
    match paths {
        Some(paths) => std::iter::once(PlatformInput::FileDrop(FileDropEvent::Entered {
            position: first,
            paths: ExternalPaths(paths.into()),
        }))
        .chain(
            points
                .iter()
                .map(|&position| PlatformInput::FileDrop(FileDropEvent::Pending { position })),
        )
        // The release GPUI makes of a drop's Submit, without the app
        // activation Submit brings (a review never brings the app forward).
        .chain([
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: last,
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
            PlatformInput::FileDrop(FileDropEvent::Exited),
        ])
        .collect(),
        None => std::iter::once(PlatformInput::MouseMove(MouseMoveEvent {
            position: first,
            pressed_button: None,
            modifiers: Modifiers::default(),
        }))
        .chain(std::iter::once(PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position: first,
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        })))
        .chain(moves(Some(MouseButton::Left)))
        .chain(std::iter::once(PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position: last,
            modifiers: Modifiers::default(),
            click_count: 1,
        })))
        .collect(),
    }
}

/// Sends a review pointer path into the first editor window, one step a
/// frame, so each event meets the hitboxes the last frame drew.
#[cfg(debug_assertions)]
fn review_key(key: &str, cx: &mut App) {
    // The window holding the keyboard (a sign-in or What's New card takes
    // it from the editor); else the first editor.
    let target = cx.windows().into_iter().find(|handle| {
        handle
            .update(cx, |_, window, _| window.is_window_active())
            .unwrap_or(false)
    });
    let fallback = || cx.default_global::<Entries>().editors.first().map(|e| e.1);
    let Some(handle) = target.or_else(fallback) else {
        return;
    };
    let Ok(keystroke) = gpui::Keystroke::parse(key) else {
        return;
    };
    let _ = cx.update_window(handle, |_, window, cx| {
        window.dispatch_event(
            PlatformInput::KeyDown(gpui::KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            }),
            cx,
        );
        window.dispatch_event(PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }), cx);
    });
}

#[cfg(debug_assertions)]
fn review_input(points: Vec<Point<Pixels>>, paths: Option<Vec<PathBuf>>, cx: &mut App) {
    let Some(&(_, handle)) = cx.default_global::<Entries>().editors.first() else {
        return;
    };
    let steps = review_steps(&points, paths);
    cx.spawn(async move |cx| {
        for step in steps {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(32))
                .await;
            if cx
                .update_window(handle, |_, window, cx| {
                    window.dispatch_event(step, cx);
                    window.refresh();
                })
                .is_err()
            {
                return;
            }
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::{EntryQueue, admit};
    #[test]
    fn finder_files_and_links_are_admitted_and_others_explained() {
        let mut queue = EntryQueue::default();
        #[cfg(not(windows))]
        let launch = "file:///tmp/Launch%20Film";
        #[cfg(windows)]
        let launch = "file:///C:/tmp/Launch%20Film";
        assert_eq!(admit(&mut queue, &format!("{launch}.pmv")), None);
        assert_eq!(admit(&mut queue, &format!("{launch}.PMV")), None);
        assert_eq!(admit(&mut queue, "powermove://auth?state=s&token=t"), None);
        assert_eq!(queue.pending(), (1, 2));
        #[cfg(not(windows))]
        let notes = "file:///tmp/notes.txt";
        #[cfg(windows)]
        let notes = "file:///C:/tmp/notes.txt";
        assert_eq!(
            admit(&mut queue, notes),
            Some("Powermove opens Powermove projects (.pmv files).")
        );
        for link in [
            "powermove://store/x",
            "powermove://auth?state=s",
            "nonsense",
        ] {
            assert_eq!(
                admit(&mut queue, link),
                Some("Ignored a powermove:// link that is not a sign-in.")
            );
        }
        assert_eq!(queue.pending(), (1, 2));
    }
}

/// A plan was just bought: Aerolite's credits run only Aero, so new agent
/// threads start on Aero from now on (the person can still pick another).
/// Without it a buyer signed in to Codex or Claude Code stayed there.
fn prefer_aero(cx: &mut App) {
    let editors = cx.default_global::<Entries>().editors.clone();
    let Some(kernel) = editors
        .iter()
        .find_map(|(editor, _)| editor.upgrade())
        .map(|editor| editor.read(cx).kernel.clone())
    else {
        return;
    };
    drop(kernel.state_transaction(aero_setting()));
}
fn aero_setting() -> pm_kernel::state::StateTransaction {
    pm_kernel::state::StateTransaction {
        expected_revision: None,
        ops: vec![pm_kernel::state::StateOp::Setting {
            key: "agentProvider".into(),
            value: Some("aero".into()),
        }],
    }
}

#[cfg(test)]
mod prefer_aero_tests {
    /// The setting a purchase writes is the one onboarding writes (a chosen
    /// `aero` wins over a Codex or Claude Code sign-in: `default_provider`).
    #[test]
    fn a_purchase_points_new_threads_at_aero() {
        let t = super::aero_setting();
        let [pm_kernel::state::StateOp::Setting { key, value }] = t.ops.as_slice() else {
            panic!("one setting");
        };
        assert_eq!(key, "agentProvider");
        assert_eq!(value.as_ref().and_then(|v| v.as_str()), Some("aero"));
    }
}
