//! The window, the tray icon and the Windows alerts. The page is `ui/index.html`; the work happens
//! in `worker.rs`. The page is only in memory while the window is open.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};

use anyhow::{Context, Result};
use serde::Deserialize;
use tao::dpi::LogicalSize;
use tao::event::{Event as Tao, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
use tao::window::{Theme, Window, WindowBuilder};
use tauri_winrt_notification::Toast;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
use wry::{DragDropEvent, NewWindowResponse, WebContext, WebView, WebViewBuilder};

use crate::install::is_ipa;
use crate::renew::{self, DAY, Hours};
use crate::store::{Store, WRONG_START};
use crate::view::{Alert, Answer, Change, Command, Event, State};
use crate::{choose_tls, inbox, now, worker};

/// Must match `install.ps1`, which registers the name Windows shows on alerts.
const APP_ID: &str = "IpaInstaller.App";
const PAGE: &str = include_str!("../ui/index.html");
/// 32 x 32 pixels, made by `ui/icon.py`.
const ICON: &[u8] = include_bytes!("../ui/icon.rgba");

enum Message {
    Worker(Event),
    Page(PageMessage),
    Hover(bool),
    Picked(PathBuf),
    Show,
    RenewAll,
    Retry,
    Quit,
}

/// What the page sends. `Debug` is left out on purpose: one of these holds a password.
#[derive(Deserialize)]
#[serde(tag = "do", rename_all = "lowercase")]
enum PageMessage {
    Ready,
    Renew,
    Retry,
    Look,
    Choose,
    Install {
        file: String,
        iphone: Option<String>,
    },
    SignIn {
        email: String,
        password: String,
    },
    SignOut,
    Set {
        change: Change,
    },
    Forget {
        id: String,
    },
    Copy {
        id: String,
    },
    Back {
        id: String,
    },
    Restore {
        id: String,
    },
    Check,
    Dismiss,
    Folder,
    Crashes,
    Inbox,
    Answer {
        answer: Answer,
    },
    Quit,
}

pub fn run() {
    let background = std::env::args().any(|a| a == "--background");
    let quit = std::env::args().any(|a| a == "--quit");
    let Some(signals) = Signals::first_copy(quit, background) else {
        return;
    };
    if let Err(error) = Store::open()
        && error.to_string() == WRONG_START
    {
        // Every alert about the apps would be wrong, so end instead.
        Toast::new(APP_ID)
            .title("IPA Installer did not start")
            .text1(WRONG_START)
            .show()
            .ok();
        std::process::exit(1);
    }
    choose_tls();

    let event_loop = EventLoopBuilder::<Message>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    signals.listen(proxy.clone());
    let tray_events = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |event| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            tray_events.send_event(Message::Show).ok();
        }
    }));
    let menu_events = proxy.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        let message = match event.id.0.as_str() {
            "open" => Message::Show,
            "renew" => Message::RenewAll,
            "quit" => Message::Quit,
            _ => return,
        };
        menu_events.send_event(message).ok();
    })));

    let (commands, command_queue) = channel();
    let (answers, answer_queue) = channel();
    let publish = proxy.clone();
    worker::start(
        command_queue,
        answer_queue,
        Box::new(move |event| {
            publish.send_event(Message::Worker(event)).ok();
        }),
    );

    let mut app = App {
        proxy,
        commands,
        answers,
        state: None,
        page: None,
        tray: None,
    };
    let mut open_at_start = !background;
    event_loop.run(move |event, target, flow| {
        *flow = ControlFlow::Wait;
        if std::mem::take(&mut open_at_start) {
            app.show(target);
        }
        match event {
            Tao::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => app.page = None,
            Tao::UserEvent(message) => {
                if app.handle(message, target) {
                    // Takes the icon away now; otherwise it lingers until the mouse passes over it.
                    app.tray = None;
                    *flow = ControlFlow::Exit;
                }
            }
            _ => {}
        }
    });
}

struct App {
    proxy: EventLoopProxy<Message>,
    commands: Sender<Command>,
    answers: Sender<Answer>,
    state: Option<Box<State>>,
    page: Option<Page>,
    tray: Option<Tray>,
}

/// The web view goes first when this is dropped, then its window.
struct Page {
    web: WebView,
    window: Window,
    _context: WebContext,
}

struct Tray {
    icon: TrayIcon,
    status: MenuItem,
}

impl App {
    /// Returns true when the app should end.
    fn handle(&mut self, message: Message, target: &EventLoopWindowTarget<Message>) -> bool {
        match message {
            Message::Worker(Event::Quit) => return true,
            Message::Worker(Event::Alert(alert)) => self.alert(alert),
            Message::Worker(Event::State(state)) => {
                self.state = Some(state);
                self.update_tray();
                self.draw();
            }
            Message::Page(message) => return self.page_message(message),
            Message::Hover(on) => {
                if let Some(page) = &self.page {
                    page.web
                        .evaluate_script(&format!("document.body.classList.toggle('drop', {on})"))
                        .ok();
                }
            }
            Message::Picked(ipa) => self.when_idle(Command::Install(ipa, None)),
            Message::Show => self.show(target),
            Message::RenewAll => self.when_idle(Command::RenewAll),
            Message::Retry => self.when_idle(Command::Retry),
            Message::Quit => return self.quit(),
        }
        false
    }

    fn page_message(&mut self, message: PageMessage) -> bool {
        match message {
            PageMessage::Ready => self.draw(),
            PageMessage::Renew => self.when_idle(Command::RenewAll),
            PageMessage::Retry => self.when_idle(Command::Retry),
            PageMessage::Look => self.when_idle(Command::Look),
            PageMessage::Choose => self.choose(),
            PageMessage::Install { file, iphone } => {
                let listed = |s: &State| s.files.iter().any(|f| f.file == file);
                if let Some(dir) = inbox::folder()
                    && self.state.as_deref().is_some_and(listed)
                {
                    self.when_idle(Command::Install(dir.join(file), iphone));
                }
            }
            PageMessage::SignIn { email, password } => {
                self.when_idle(Command::SignIn { email, password });
            }
            PageMessage::SignOut => self.when_idle(Command::SignOut),
            PageMessage::Set { change } => self.send(Command::Set(change)),
            PageMessage::Forget { id } => self.when_idle(Command::Forget(id)),
            PageMessage::Copy { id } => self.when_idle(Command::Copy(id)),
            PageMessage::Back { id } => self.when_idle(Command::Back(id)),
            PageMessage::Restore { id } => self.when_idle(Command::Restore(id)),
            PageMessage::Check => self.when_idle(Command::Check),
            PageMessage::Dismiss => self.send(Command::Dismiss),
            PageMessage::Folder => {
                if let Ok(dir) = Store::open().and_then(|store| store.ipa_dir()) {
                    open_folder(&dir);
                }
            }
            PageMessage::Crashes => {
                if let Ok(dir) = Store::open().map(|store| store.crash_dir())
                    && std::fs::create_dir_all(&dir).is_ok()
                {
                    open_folder(&dir);
                }
            }
            PageMessage::Inbox => {
                if let Some(dir) = inbox::place()
                    && std::fs::create_dir_all(&dir).is_ok()
                {
                    open_folder(&dir);
                }
            }
            PageMessage::Answer { answer } => {
                self.answers.send(answer).ok();
            }
            PageMessage::Quit => return self.quit(),
        }
        false
    }

    fn send(&self, command: Command) {
        self.commands.send(command).ok();
    }

    /// Drops the command while another job runs, so nothing starts later by surprise.
    fn when_idle(&self, command: Command) {
        if self.state.as_ref().is_some_and(|s| s.busy.is_none()) {
            self.send(command);
        }
    }

    /// Lets a running job finish first. True when there is no worker left to wait for.
    fn quit(&mut self) -> bool {
        self.page = None;
        // A job that waits for an answer would otherwise wait up to 10 minutes.
        self.answers.send(Answer::Cancel).ok();
        self.commands.send(Command::Quit).is_err()
    }

    fn draw(&self) {
        if let (Some(page), Some(state)) = (&self.page, &self.state)
            && let Ok(json) = serde_json::to_string(state)
        {
            page.web.evaluate_script(&format!("render({json})")).ok();
        }
    }

    fn show(&mut self, target: &EventLoopWindowTarget<Message>) {
        if self.page.is_none() {
            match self.open(target) {
                Ok(page) => self.page = Some(page),
                Err(error) => {
                    rfd::MessageDialog::new()
                        .set_title("IPA Installer")
                        .set_level(rfd::MessageLevel::Error)
                        .set_description(format!("The window can't open: {error:#}"))
                        .show();
                }
            }
        }
        if let Some(page) = &self.page {
            page.window.set_minimized(false);
            page.window.set_focus();
        }
    }

    fn open(&self, target: &EventLoopWindowTarget<Message>) -> Result<Page> {
        let window = WindowBuilder::new()
            .with_title("IPA Installer")
            .with_inner_size(LogicalSize::new(820.0, 600.0))
            .with_min_inner_size(LogicalSize::new(480.0, 420.0))
            .with_window_icon(tao::window::Icon::from_rgba(ICON.to_vec(), 32, 32).ok())
            .build(target)?;
        let background = match window.theme() {
            Theme::Dark => (29, 32, 34, 255),
            _ => (251, 252, 253, 255),
        };
        let mut context = WebContext::new(Some(Store::open()?.dir().join("webview")));
        let messages = self.proxy.clone();
        let drops = self.proxy.clone();
        let web = WebViewBuilder::new_with_web_context(&mut context)
            .with_html(PAGE)
            .with_background_color(background)
            .with_incognito(true)
            .with_general_autofill_enabled(false)
            .with_devtools(false)
            // Only the built-in page may load: nothing it shows can lead elsewhere.
            .with_navigation_handler(|url| {
                url == "about:blank" || url.starts_with("data:text/html")
            })
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_ipc_handler(move |request| {
                if let Ok(message) = serde_json::from_str(request.body()) {
                    messages.send_event(Message::Page(message)).ok();
                }
            })
            .with_drag_drop_handler(move |event| {
                match event {
                    DragDropEvent::Enter { paths, .. } => {
                        let good = paths.iter().any(|p| is_ipa(p));
                        drops.send_event(Message::Hover(good)).ok();
                    }
                    DragDropEvent::Drop { paths, .. } => {
                        drops.send_event(Message::Hover(false)).ok();
                        if let Some(ipa) = paths.into_iter().find(|p| is_ipa(p)) {
                            drops.send_event(Message::Picked(ipa)).ok();
                        }
                    }
                    DragDropEvent::Leave => {
                        drops.send_event(Message::Hover(false)).ok();
                    }
                    _ => {}
                }
                true
            })
            .build(&window)
            .context("Microsoft Edge WebView2 did not start")?;
        Ok(Page {
            web,
            window,
            _context: context,
        })
    }

    fn choose(&self) {
        let Some(page) = &self.page else { return };
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title("Choose an IPA")
            .add_filter("iPhone app", &["ipa"])
            .set_parent(&page.window);
        if let Some(dir) = inbox::folder() {
            dialog = dialog.set_directory(dir);
        }
        let picked = dialog.pick_file();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread().build() else {
                return;
            };
            if let Some(file) = runtime.block_on(picked) {
                proxy
                    .send_event(Message::Picked(file.path().to_path_buf()))
                    .ok();
            }
        });
    }

    fn update_tray(&mut self) {
        let Some(state) = &self.state else { return };
        if !state.settings.tray {
            self.tray = None;
            return;
        }
        let text = tray_text(state, now());
        if self.tray.is_none() {
            self.tray = Tray::new().ok();
        }
        if let Some(tray) = &self.tray {
            tray.status.set_text(&text);
            tray.icon
                .set_tooltip(Some(format!("IPA Installer\n{text}")))
                .ok();
        }
    }

    fn alert(&self, alert: Alert) {
        let proxy = self.proxy.clone();
        let retries = alert.button == Some("Try now");
        let mut toast = Toast::new(APP_ID).title(&alert.title).text1(&alert.text);
        if let Some(button) = alert.button {
            toast = toast.add_button(button, "button");
        }
        toast
            .on_activated(move |action| {
                if retries && action.as_deref() == Some("button") {
                    proxy.send_event(Message::Retry).ok();
                }
                proxy.send_event(Message::Show).ok();
                Ok(())
            })
            .show()
            .ok();
    }
}

impl Tray {
    fn new() -> Result<Self> {
        let status = MenuItem::with_id("status", "", false, None);
        let menu = Menu::with_items(&[
            &status,
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id("open", "Open IPA Installer", true, None),
            &MenuItem::with_id("renew", "Renew all now", true, None),
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id("quit", "Quit (stops renewal)", true, None),
        ])?;
        let icon = TrayIconBuilder::new()
            .with_icon(tray_icon::Icon::from_rgba(ICON.to_vec(), 32, 32)?)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()?;
        Ok(Self { icon, status })
    }
}

fn tray_text(state: &State, now: i64) -> String {
    if let Some(busy) = &state.busy {
        return busy.title.clone();
    }
    let Some(soonest) = state.apps.iter().map(|a| a.expires).min() else {
        return "No apps to renew yet".into();
    };
    if state.account.is_none() {
        return "Sign in to Apple to renew".into();
    }
    if state.problem.is_some() {
        // With several iPhones, only the one with the problem runs out.
        let stuck = state.apps.iter().filter(|app| {
            let own = state.iphones.iter().find(|p| p.mark == app.iphone);
            own.is_none_or(|p| p.problem.is_some())
        });
        let soonest = stuck.map(|app| app.expires).min().unwrap_or(soonest);
        return format!("Not renewed yet: {}", renew::left_text(soonest, now));
    }
    match renew::days_left(soonest - state.lead_days * DAY, now) {
        0 if state.settings.hours == Hours::Night && soonest - now > 2 * DAY => {
            "Renewing tonight".into()
        }
        0 => "Renewing shortly".into(),
        1 => "Next renewal: within a day".into(),
        days => format!("Next renewal: in {days} days"),
    }
}

/// Lets a second start of the app reach the copy that already runs.
struct Signals {
    show: HANDLE,
    quit: HANDLE,
}

// Event handles may be used from any thread.
unsafe impl Send for Signals {}

impl Signals {
    /// `None` when this start has nothing more to do.
    fn first_copy(quit: bool, background: bool) -> Option<Self> {
        let (show_event, running) = named_event("Local\\IpaInstaller.Show");
        let (quit_event, _) = named_event("Local\\IpaInstaller.Quit");
        if running {
            let signal = if quit { quit_event } else { show_event };
            if quit || !background {
                // SAFETY: both calls take plain values, and the handle was just opened.
                unsafe {
                    AllowSetForegroundWindow(ASFW_ANY);
                    SetEvent(signal);
                }
            }
        }
        (!running && !quit).then_some(Self {
            show: show_event,
            quit: quit_event,
        })
    }

    fn listen(self, proxy: EventLoopProxy<Message>) {
        std::thread::spawn(move || {
            let signals = self;
            let handles = [signals.show, signals.quit];
            loop {
                // SAFETY: the two handles stay open for the life of the process.
                let signal = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                let message = match signal {
                    WAIT_OBJECT_0 => Message::Show,
                    1 => Message::Quit,
                    _ => return,
                };
                if proxy.send_event(message).is_err() {
                    return;
                }
            }
        });
    }
}

fn open_folder(dir: &Path) {
    std::process::Command::new("explorer.exe")
        .arg(dir)
        .spawn()
        .ok();
}

/// Opens the event, and says whether another copy had already made it.
fn named_event(name: &str) -> (HANDLE, bool) {
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // SAFETY: the name is null-terminated and outlives the call.
    unsafe {
        let event = CreateEventW(std::ptr::null(), 0, 0, name.as_ptr());
        (event, GetLastError() == ERROR_ALREADY_EXISTS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_messages_are_understood() {
        for text in [
            r#"{"do":"ready"}"#,
            r#"{"do":"signin","email":"a@example.com","password":"b"}"#,
            r#"{"do":"set","change":{"key":"alerts","value":"every"}}"#,
            r#"{"do":"answer","answer":{"kind":"pick","value":1}}"#,
            r#"{"do":"look"}"#,
            r#"{"do":"install","file":"App-1.0.ipa"}"#,
            r#"{"do":"inbox"}"#,
            r#"{"do":"crashes"}"#,
            r#"{"do":"check"}"#,
            r#"{"do":"copy","id":"com.example.app.TEAM123456"}"#,
            r#"{"do":"back","id":"com.example.app.TEAM123456"}"#,
            r#"{"do":"restore","id":"com.example.app.TEAM123456"}"#,
            r#"{"do":"set","change":{"key":"builds","value":{"id":"a","repo":"me/app"}}}"#,
            r#"{"do":"forget","id":"com.example.app.TEAM123456"}"#,
        ] {
            assert!(serde_json::from_str::<PageMessage>(text).is_ok(), "{text}");
        }
    }

    #[test]
    fn the_icon_has_the_right_size() {
        assert_eq!(ICON.len(), 32 * 32 * 4);
    }
}
