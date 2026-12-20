//! X Input Method client for X11 windows.
//!
//! winit places the input method's candidate window with `XSetICValues(XNPreeditAttributes,
//! XNSpotLocation)`. libX11 before 1.8.2 rejects `XNSpotLocation` for an `XIMPreeditCallbacks`
//! context (freedesktop bug 1580), so on those systems the candidate window stays in the corner
//! of the window while composing inline. Winc keeps its own XIM context on X11, sends the spot
//! directly through the XIM protocol, and keeps using preedit callbacks so composition stays
//! inline. Displays without an XIM server, and Wayland, leave the input method to winit.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use cpui_render::Rect;
use winit::window::Window as WinitWindow;
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask, KEY_PRESS_EVENT,
    KEY_RELEASE_EVENT, KeyPressEvent, Window,
};
use x11rb::rust_connection::RustConnection;
use zed_xim::x11rb::{HasConnection, X11rbClient};
use zed_xim::{
    AHashMap, Attribute, AttributeName, CaretDirection, CaretStyle, Client, ClientError,
    ClientHandler, ForwardEventFlag, InputStyle, Point, PreeditDrawStatus, Request,
};

use winit::event::Ime;

type XimClient = X11rbClient<RustConnection>;

/// How long the input method has to answer a key press before the key goes to the application.
const KEY_TIMEOUT: Duration = Duration::from_millis(200);
/// How long to wait for the input method to open and create its first context.
const OPEN_TIMEOUT: Duration = Duration::from_millis(1000);
/// How long to wait for the input method's reply to creating another context.
const IC_TIMEOUT: Duration = Duration::from_millis(500);
/// How long to wait for the raw key event matching a winit key event.
const RAW_KEY_TIMEOUT: Duration = Duration::from_millis(50);
/// How often a failed connection to an input method is tried again.
const RETRY: Duration = Duration::from_secs(5);
/// How often the event loop checks the input method while a text field is focused, so that
/// commits and preedit changes that arrive without a window event (such as picking a candidate
/// with the pointer) are shown.
pub(crate) const POLL: Duration = Duration::from_millis(50);

/// The XIM connection, made on the first focused text field and dropped when it fails.
static XIM: OnceLock<Mutex<State>> = OnceLock::new();

#[derive(Default)]
struct State {
    xim: Option<Xim>,
    retry_at: Option<Instant>,
}

fn lock() -> MutexGuard<'static, State> {
    XIM.get_or_init(|| Mutex::new(State::default()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Enables or disables the input method for an X11 window's focused text field, at `area` in
/// logical pixels. Returns whether this connection handles the window's input; false leaves it to
/// winit.
pub(crate) fn sync(
    window: &WinitWindow,
    enabled: bool,
    area: Option<Rect>,
    switched: bool,
) -> bool {
    let Some(id) = super::x11_id(window) else {
        return false;
    };
    let scale = window.scale_factor();
    let spot = area.map(|area| (physical(area.x, scale), physical(area.y, scale)));
    let mut state = lock();
    if state.xim.is_none() {
        if !enabled {
            return false;
        }
        if state.retry_at.is_some_and(|at| Instant::now() < at) {
            return false;
        }
        match Xim::open(id) {
            Some(xim) => {
                state.xim = Some(xim);
                state.retry_at = None;
                // winit's input method may have been used before, or after a failure.
                window.set_ime_allowed(false);
            }
            None => {
                state.retry_at = Some(Instant::now() + RETRY);
                return false;
            }
        }
    }
    let Some(xim) = state.xim.as_mut() else {
        return false;
    };
    if xim
        .sync(id, enabled, spot, switched, window.has_focus())
        .is_err()
    {
        state.xim = None;
        state.retry_at = Some(Instant::now() + RETRY);
        return false;
    }
    true
}

/// Tells the input method that the window gained or lost the keyboard focus.
pub(crate) fn focus(window: &WinitWindow, focused: bool) {
    let Some(id) = super::x11_id(window) else {
        return;
    };
    let mut state = lock();
    let Some(xim) = state.xim.as_mut() else {
        return;
    };
    if xim.focus(id, focused).is_err() {
        state.xim = None;
        state.retry_at = Some(Instant::now() + RETRY);
    }
}

/// Forwards a key event of an X11 window to the input method; returns whether it consumed the
/// key, in which case the application must not handle it.
pub(crate) fn key(window: &WinitWindow, pressed: bool) -> bool {
    let Some(id) = super::x11_id(window) else {
        return false;
    };
    let mut state = lock();
    let Some(xim) = state.xim.as_mut() else {
        return false;
    };
    match xim.key(id, pressed) {
        Ok(consumed) => consumed,
        Err(()) => {
            state.xim = None;
            state.retry_at = Some(Instant::now() + RETRY);
            false
        }
    }
}

/// Removes the input context of a closed window.
pub(crate) fn close(window: &WinitWindow) {
    let Some(id) = super::x11_id(window) else {
        return;
    };
    let mut state = lock();
    let Some(xim) = state.xim.as_mut() else {
        return;
    };
    if xim.close(id).is_err() {
        state.xim = None;
        state.retry_at = Some(Instant::now() + RETRY);
    }
}

/// Whether a text field wants the input method on some window.
pub(crate) fn active() -> bool {
    lock().xim.as_ref().is_some_and(|xim| {
        xim.windows
            .values()
            .any(|window| window.enabled && window.focused)
    })
}

/// Handles the input method's pending messages and returns whether any text changed.
pub(crate) fn poll() -> bool {
    let mut state = lock();
    let Some(xim) = state.xim.as_mut() else {
        return false;
    };
    if xim.pump().is_err() {
        state.xim = None;
        state.retry_at = Some(Instant::now() + RETRY);
        return false;
    }
    !xim.handler.events.is_empty()
}

/// Takes the text the input method produced for `window`.
pub(crate) fn take_text(window: Option<&WinitWindow>) -> Vec<Ime> {
    let Some(id) = window.and_then(super::x11_id) else {
        return Vec::new();
    };
    let mut state = lock();
    let Some(xim) = state.xim.as_mut() else {
        return Vec::new();
    };
    if xim.pump().is_err() {
        state.xim = None;
        state.retry_at = Some(Instant::now() + RETRY);
        return Vec::new();
    }
    xim.take_text(id)
}

fn physical(value: f32, scale: f64) -> i16 {
    (f64::from(value) * scale)
        .round()
        .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
}

/// The locale the input method is opened with, as Xlib passes the current locale.
fn locale() -> String {
    ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
        .unwrap_or_else(|| "C".to_owned())
}

/// The XIM server named by `XMODIFIERS`, or the first one in `XIM_SERVERS`.
fn server_name(conn: &RustConnection, screen: usize) -> Option<String> {
    if let Some(name) = std::env::var("XMODIFIERS")
        .ok()
        .and_then(|value| value.strip_prefix("@im=").map(str::to_owned))
        .filter(|name| !name.is_empty())
    {
        return Some(name);
    }
    let root = conn.setup().roots.get(screen)?.root;
    let servers = conn
        .intern_atom(false, b"XIM_SERVERS")
        .ok()?
        .reply()
        .ok()?
        .atom;
    let reply = conn
        .get_property(false, root, servers, AtomEnum::ATOM, 0, u32::MAX)
        .ok()?
        .reply()
        .ok()?;
    for atom in reply.value32()? {
        let Ok(cookie) = conn.get_atom_name(atom) else {
            continue;
        };
        let Ok(reply) = cookie.reply() else {
            continue;
        };
        let Ok(name) = String::from_utf8(reply.name) else {
            continue;
        };
        if let Some(name) = name.strip_prefix("@server=") {
            return Some(name.to_owned());
        }
    }
    None
}

/// The spot of the input method's caret inside one input context.
fn spot_attributes(client: &XimClient, (x, y): (i16, i16)) -> Vec<Attribute> {
    client
        .build_ic_attributes()
        .nested_list(AttributeName::PreeditAttributes, |list| {
            list.push(AttributeName::SpotLocation, Point { x, y });
        })
        .build()
}

/// A connected XIM server and the windows it serves.
struct Xim {
    client: XimClient,
    handler: Handler,
    windows: HashMap<Window, WindowState>,
    /// The window whose input context has the input focus.
    active: Option<Window>,
    /// Synchronous key events waiting for their `SyncReply`.
    pending_sync: u64,
    protocol: Atom,
}

#[derive(Default)]
struct WindowState {
    /// A text field in the window wants the input method.
    enabled: bool,
    /// The window has the keyboard focus.
    focused: bool,
    /// Key events are selected on our connection for this window.
    selected: bool,
    /// The spot last sent, in physical pixels of the window.
    spot: Option<(i16, i16)>,
    /// Raw key events not yet matched with winit's key events.
    keys: VecDeque<KeyPressEvent>,
}

impl Xim {
    /// Connects to the XIM server and opens the first input context for `window`.
    fn open(window: Window) -> Option<Self> {
        let (conn, screen) = RustConnection::connect(None).ok()?;
        let name = server_name(&conn, screen)?;
        let client = X11rbClient::init(conn, screen, Some(&name)).ok()?;
        let protocol = client
            .conn()
            .intern_atom(false, b"_XIM_PROTOCOL")
            .ok()?
            .reply()
            .ok()?
            .atom;
        let mut xim = Xim {
            client,
            handler: Handler::new(window),
            windows: HashMap::from([(window, WindowState::default())]),
            active: None,
            pending_sync: 0,
            protocol,
        };
        let deadline = Instant::now() + OPEN_TIMEOUT;
        let ready = xim
            .pump_until(deadline, |xim| xim.handler.ics.contains_key(&window))
            .ok()?;
        ready.then_some(xim)
    }

    /// Opens an input context for `window` if it has none.
    fn ensure_ic(&mut self, window: Window) -> Result<u16, ()> {
        if let Some(&ic) = self.handler.ics.get(&window) {
            return Ok(ic);
        }
        let im = self.handler.im_id;
        self.handler
            .create_ic(&mut self.client, im, window)
            .map_err(|_| ())?;
        let deadline = Instant::now() + IC_TIMEOUT;
        if !self.pump_until(deadline, |xim| xim.handler.ics.contains_key(&window))? {
            return Err(());
        }
        self.handler.ics.get(&window).copied().ok_or(())
    }

    fn sync(
        &mut self,
        window: Window,
        enabled: bool,
        spot: Option<(i16, i16)>,
        switched: bool,
        focused: bool,
    ) -> Result<(), ()> {
        self.pump()?;
        self.windows.entry(window).or_default().focused = focused;
        if enabled {
            let ic = self.ensure_ic(window)?;
            if switched {
                self.client
                    .reset_ic(self.handler.im_id, ic)
                    .map_err(|_| ())?;
                self.handler.clear_preedit(ic);
            }
            let state = self.windows.entry(window).or_default();
            let update = state.spot != spot || !state.enabled;
            state.enabled = true;
            state.spot = spot;
            if update && let Some(spot) = spot {
                self.set_spot(ic, spot)?;
            }
        } else {
            let was_enabled = {
                let state = self.windows.entry(window).or_default();
                std::mem::replace(&mut state.enabled, false)
            };
            if was_enabled && let Some(&ic) = self.handler.ics.get(&window) {
                let _ = self.client.reset_ic(self.handler.im_id, ic);
                self.handler.clear_preedit(ic);
            }
        }
        self.apply_focus()
    }

    fn focus(&mut self, window: Window, focused: bool) -> Result<(), ()> {
        self.pump()?;
        let state = self.windows.entry(window).or_default();
        state.focused = focused;
        if !focused {
            state.keys.clear();
        }
        self.apply_focus()
    }

    /// Gives the input focus and the key events to the window that wants both, and takes them
    /// from any other.
    fn apply_focus(&mut self) -> Result<(), ()> {
        let desired = self
            .windows
            .iter()
            .find_map(|(&window, state)| (state.enabled && state.focused).then_some(window));
        if desired == self.active {
            return Ok(());
        }
        let im = self.handler.im_id;
        if let Some(old) = self.active {
            if let Some(&ic) = self.handler.ics.get(&old) {
                let _ = self.client.unset_focus(im, ic);
            }
            if let Some(state) = self.windows.get_mut(&old) {
                state.selected = false;
                state.keys.clear();
            }
            let _ = self.select_keys(old, false);
        }
        if let Some(new) = desired {
            if let Some(&ic) = self.handler.ics.get(&new) {
                self.client.set_focus(im, ic).map_err(|_| ())?;
                if let Some(spot) = self.windows.get(&new).and_then(|state| state.spot) {
                    self.set_spot(ic, spot)?;
                }
            }
            if let Some(state) = self.windows.get_mut(&new) {
                state.selected = true;
                state.keys.clear();
            }
            self.select_keys(new, true)?;
        }
        self.active = desired;
        Ok(())
    }

    /// Selects or clears the key events our connection receives for `window`, leaving winit's
    /// selection alone.
    fn select_keys(&self, window: Window, on: bool) -> Result<(), ()> {
        let mask = if on {
            EventMask::KEY_PRESS | EventMask::KEY_RELEASE
        } else {
            EventMask::NO_EVENT
        };
        let aux = ChangeWindowAttributesAux::new().event_mask(mask);
        let conn = self.client.conn();
        conn.change_window_attributes(window, &aux)
            .map_err(|_| ())?;
        conn.flush().map_err(|_| ())?;
        Ok(())
    }

    fn set_spot(&mut self, ic: u16, spot: (i16, i16)) -> Result<(), ()> {
        let attributes = spot_attributes(&self.client, spot);
        if !attributes.is_empty() {
            self.client
                .set_ic_values(self.handler.im_id, ic, attributes)
                .map_err(|_| ())?;
        }
        self.handler.spots.insert(ic, spot);
        Ok(())
    }

    fn key(&mut self, window: Window, pressed: bool) -> Result<bool, ()> {
        if self.active != Some(window) {
            return Ok(false);
        }
        let Some(&ic) = self.handler.ics.get(&window) else {
            return Ok(false);
        };
        let want = if pressed {
            KEY_PRESS_EVENT
        } else {
            KEY_RELEASE_EVENT
        };
        let Some(raw) = self.raw_key(window, want)? else {
            return Ok(false);
        };
        if !pressed {
            self.client
                .forward_event(self.handler.im_id, ic, ForwardEventFlag::empty(), &raw)
                .map_err(|_| ())?;
            return Ok(false);
        }
        self.handler.expected = Some((raw.detail, raw.response_type));
        self.handler.forwarded = false;
        self.pending_sync = self.pending_sync.saturating_add(1);
        self.client
            .forward_event(self.handler.im_id, ic, ForwardEventFlag::SYNCHRONOUS, &raw)
            .map_err(|_| ())?;
        let deadline = Instant::now() + KEY_TIMEOUT;
        let result = loop {
            self.pump()?;
            if self.pending_sync == 0 {
                // The server may forward an unconsumed event just after the reply.
                self.pump()?;
                break Ok(!self.handler.forwarded);
            }
            let now = Instant::now();
            if now >= deadline {
                break Err(());
            }
            std::thread::sleep((deadline - now).min(Duration::from_millis(1)));
        };
        self.handler.expected = None;
        result
    }

    /// The raw X key event matching the next winit key event of `window`.
    fn raw_key(&mut self, window: Window, want: u8) -> Result<Option<KeyPressEvent>, ()> {
        let deadline = Instant::now() + RAW_KEY_TIMEOUT;
        loop {
            self.pump()?;
            if let Some(state) = self.windows.get_mut(&window) {
                while let Some(front) = state.keys.front() {
                    if front.response_type == want {
                        return Ok(state.keys.pop_front());
                    }
                    // A release or press winit did not report: drop it to stay in step.
                    state.keys.pop_front();
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            std::thread::sleep((deadline - now).min(Duration::from_millis(1)));
        }
    }

    fn close(&mut self, window: Window) -> Result<(), ()> {
        self.pump()?;
        let Some(state) = self.windows.remove(&window) else {
            return Ok(());
        };
        if let Some(ic) = self.handler.ics.remove(&window) {
            self.handler.windows_by_ic.remove(&ic);
            self.handler.spots.remove(&ic);
            self.handler.preedit.remove(&ic);
            let _ = self.client.destroy_ic(self.handler.im_id, ic);
        }
        if state.selected {
            let _ = self.select_keys(window, false);
        }
        self.handler.events.retain(|(at, _)| *at != window);
        if self.active == Some(window) {
            self.active = None;
        }
        self.apply_focus()
    }

    fn take_text(&mut self, window: Window) -> Vec<Ime> {
        let mut taken = Vec::new();
        let mut kept = Vec::with_capacity(self.handler.events.len());
        for (at, event) in self.handler.events.drain(..) {
            if at == window {
                taken.push(event);
            } else {
                kept.push((at, event));
            }
        }
        self.handler.events = kept;
        taken
    }

    fn pump(&mut self) -> Result<(), ()> {
        loop {
            let event = match self.client.conn().poll_for_event() {
                Ok(Some(event)) => event,
                Ok(None) => return Ok(()),
                Err(_) => return Err(()),
            };
            self.handle_event(event)?;
        }
    }

    fn pump_until(
        &mut self,
        deadline: Instant,
        mut done: impl FnMut(&Self) -> bool,
    ) -> Result<bool, ()> {
        loop {
            self.pump()?;
            if done(self) {
                return Ok(true);
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(false);
            }
            std::thread::sleep((deadline - now).min(Duration::from_millis(1)));
        }
    }

    fn handle_event(&mut self, event: Event) -> Result<(), ()> {
        if let Event::KeyPress(key) | Event::KeyRelease(key) = &event
            && let Some(state) = self.windows.get_mut(&key.event)
        {
            if state.selected {
                state.keys.push_back(*key);
            }
            return Ok(());
        }
        if self.is_sync_reply(&event) {
            self.pending_sync = self.pending_sync.saturating_sub(1);
        }
        self.client
            .filter_event(&event, &mut self.handler)
            .map_err(|_| ())?;
        if self.handler.disconnected {
            return Err(());
        }
        Ok(())
    }

    /// Whether `event` carries a `SyncReply`, which zed-xim does not report to the handler.
    fn is_sync_reply(&self, event: &Event) -> bool {
        let Event::ClientMessage(message) = event else {
            return false;
        };
        if message.type_ != self.protocol {
            return false;
        }
        let data = match message.format {
            8 => message.data.as_data8().to_vec(),
            32 => {
                let [length, atom, ..] = message.data.as_data32();
                let Ok(cookie) = self.client.conn().get_property(
                    false,
                    message.window,
                    atom,
                    AtomEnum::ANY,
                    0,
                    length,
                ) else {
                    return false;
                };
                match cookie.reply() {
                    Ok(reply) => reply.value,
                    Err(_) => return false,
                }
            }
            _ => return false,
        };
        matches!(
            zed_xim::read::<Request>(&data),
            Ok(Request::SyncReply { .. })
        )
    }
}

#[derive(Default)]
struct Preedit {
    text: Vec<char>,
    caret: usize,
}

#[derive(Default)]
struct Handler {
    im_id: u16,
    /// The window waiting for the first input context.
    pending_window: Option<Window>,
    /// The window waiting for the input context just asked for.
    pending_ic: Option<Window>,
    /// The input context of each window.
    ics: HashMap<Window, u16>,
    /// The window of each input context.
    windows_by_ic: HashMap<u16, Window>,
    /// The spot of each input context, in physical pixels of its window.
    spots: HashMap<u16, (i16, i16)>,
    /// The composition in progress of each input context.
    preedit: HashMap<u16, Preedit>,
    /// The key event being forwarded while waiting for its reply.
    expected: Option<(u8, u8)>,
    /// Whether the server returned that key event as unconsumed.
    forwarded: bool,
    /// Text changes, with the window they belong to.
    events: Vec<(Window, Ime)>,
    disconnected: bool,
}

impl Handler {
    fn new(window: Window) -> Self {
        Handler {
            pending_window: Some(window),
            ..Handler::default()
        }
    }

    fn create_ic(
        &mut self,
        client: &mut XimClient,
        im: u16,
        window: Window,
    ) -> Result<(), ClientError> {
        let attributes = client
            .build_ic_attributes()
            .push(
                AttributeName::InputStyle,
                InputStyle::PREEDIT_CALLBACKS | InputStyle::STATUS_NOTHING,
            )
            .push(AttributeName::ClientWindow, window)
            .push(AttributeName::FocusWindow, window)
            .build();
        self.pending_ic = Some(window);
        client.create_ic(im, attributes)
    }

    fn push(&mut self, ic: u16, event: Ime) {
        if let Some(&window) = self.windows_by_ic.get(&ic) {
            self.events.push((window, event));
        }
    }

    fn clear_preedit(&mut self, ic: u16) {
        if self.preedit.remove(&ic).is_some() {
            self.push(ic, Ime::Preedit(String::new(), None));
        }
    }

    fn emit_preedit(&mut self, ic: u16) {
        let Some(preedit) = self.preedit.get(&ic) else {
            return;
        };
        let text: String = preedit.text.iter().collect();
        let caret: usize = preedit
            .text
            .iter()
            .take(preedit.caret)
            .map(|c| c.len_utf8())
            .sum();
        self.push(ic, Ime::Preedit(text, Some((caret, caret))));
    }

    /// Sends the spot again when the composition starts or changes, as some input methods read
    /// it then.
    fn resend_spot(&self, client: &mut XimClient, im: u16, ic: u16) -> Result<(), ClientError> {
        if let Some(&spot) = self.spots.get(&ic) {
            let attributes = spot_attributes(client, spot);
            if !attributes.is_empty() {
                client.set_ic_values(im, ic, attributes)?;
            }
        }
        Ok(())
    }
}

impl ClientHandler<XimClient> for Handler {
    fn handle_connect(&mut self, client: &mut XimClient) -> Result<(), ClientError> {
        client.open(&locale())
    }

    fn handle_open(
        &mut self,
        client: &mut XimClient,
        input_method_id: u16,
    ) -> Result<(), ClientError> {
        self.im_id = input_method_id;
        client.get_im_values(input_method_id, &[AttributeName::QueryInputStyle])
    }

    fn handle_get_im_values(
        &mut self,
        client: &mut XimClient,
        input_method_id: u16,
        _attributes: AHashMap<AttributeName, Vec<u8>>,
    ) -> Result<(), ClientError> {
        match self.pending_window.take() {
            Some(window) => self.create_ic(client, input_method_id, window),
            None => Ok(()),
        }
    }

    fn handle_create_ic(
        &mut self,
        _client: &mut XimClient,
        _input_method_id: u16,
        input_context_id: u16,
    ) -> Result<(), ClientError> {
        if let Some(window) = self.pending_ic.take() {
            self.ics.insert(window, input_context_id);
            self.windows_by_ic.insert(input_context_id, window);
        }
        Ok(())
    }

    fn handle_commit(
        &mut self,
        _client: &mut XimClient,
        _input_method_id: u16,
        input_context_id: u16,
        text: &str,
    ) -> Result<(), ClientError> {
        self.preedit.remove(&input_context_id);
        self.push(input_context_id, Ime::Commit(text.to_owned()));
        Ok(())
    }

    fn handle_forward_event(
        &mut self,
        _client: &mut XimClient,
        _input_method_id: u16,
        _input_context_id: u16,
        _flag: ForwardEventFlag,
        xev: KeyPressEvent,
    ) -> Result<(), ClientError> {
        if self.expected == Some((xev.detail, xev.response_type)) {
            self.forwarded = true;
        }
        Ok(())
    }

    fn handle_preedit_start(
        &mut self,
        client: &mut XimClient,
        input_method_id: u16,
        input_context_id: u16,
    ) -> Result<(), ClientError> {
        self.preedit.insert(input_context_id, Preedit::default());
        self.push(input_context_id, Ime::Preedit(String::new(), None));
        self.resend_spot(client, input_method_id, input_context_id)
    }

    fn handle_preedit_draw(
        &mut self,
        client: &mut XimClient,
        input_method_id: u16,
        input_context_id: u16,
        caret: i32,
        chg_first: i32,
        chg_len: i32,
        status: PreeditDrawStatus,
        preedit_string: &str,
        _feedbacks: Vec<zed_xim::Feedback>,
    ) -> Result<(), ClientError> {
        let preedit = self.preedit.entry(input_context_id).or_default();
        let len = preedit.text.len();
        let start = (chg_first.max(0) as usize).min(len);
        let count = chg_len.max(0) as usize;
        let end = start.saturating_add(count).min(len);
        let replacement: Vec<char> = if status.contains(PreeditDrawStatus::NO_STRING) {
            Vec::new()
        } else {
            preedit_string.chars().collect()
        };
        preedit.text.splice(start..end, replacement);
        if caret >= 0 {
            preedit.caret = (caret as usize).min(preedit.text.len());
        } else {
            preedit.caret = preedit.caret.min(preedit.text.len());
        }
        self.emit_preedit(input_context_id);
        self.resend_spot(client, input_method_id, input_context_id)
    }

    fn handle_preedit_caret(
        &mut self,
        _client: &mut XimClient,
        _input_method_id: u16,
        input_context_id: u16,
        position: &mut i32,
        direction: CaretDirection,
        _style: CaretStyle,
    ) -> Result<(), ClientError> {
        if direction == CaretDirection::AbsolutePosition && *position >= 0 {
            if let Some(preedit) = self.preedit.get_mut(&input_context_id) {
                preedit.caret = (*position as usize).min(preedit.text.len());
            }
            self.emit_preedit(input_context_id);
        }
        Ok(())
    }

    fn handle_preedit_done(
        &mut self,
        _client: &mut XimClient,
        _input_method_id: u16,
        input_context_id: u16,
    ) -> Result<(), ClientError> {
        self.preedit.remove(&input_context_id);
        self.push(input_context_id, Ime::Preedit(String::new(), None));
        Ok(())
    }

    fn handle_reset_ic(
        &mut self,
        _client: &mut XimClient,
        _input_method_id: u16,
        input_context_id: u16,
        _preedit_text: &str,
    ) -> Result<(), ClientError> {
        self.preedit.remove(&input_context_id);
        self.push(input_context_id, Ime::Preedit(String::new(), None));
        Ok(())
    }

    fn handle_disconnect(&mut self) {
        self.disconnected = true;
    }
}
