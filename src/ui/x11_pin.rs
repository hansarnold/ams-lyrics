use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use tracing::debug;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{ClientMessageEvent, ConnectionExt, EventMask, CLIENT_MESSAGE_EVENT};

/// Send EWMH `_NET_WM_STATE` client messages on X11 so GNOME/Mutter keeps the
/// floating lyrics overlay permanently above all windows, sticky across workspaces,
/// and hidden from the taskbar/pager.
pub fn apply_x11_floating_state(frame: &eframe::Frame, always_on_top: bool) {
    let Ok(handle) = frame.window_handle() else {
        return;
    };

    let window_id: u32 = match handle.as_raw() {
        RawWindowHandle::Xlib(h) => h.window as u32,
        RawWindowHandle::Xcb(h) => h.window.get(),
        _ => return, // Wayland or other backend: handled via ViewportCommand
    };

    let Ok((conn, screen_num)) = x11rb::connect(None) else {
        return;
    };
    let root = conn.setup().roots[screen_num].root;

    let atom = |name: &[u8]| -> Option<u32> {
        conn.intern_atom(false, name)
            .ok()?
            .reply()
            .ok()
            .map(|r| r.atom)
    };

    let Some(net_wm_state) = atom(b"_NET_WM_STATE") else {
        return;
    };
    let Some(above) = atom(b"_NET_WM_STATE_ABOVE") else {
        return;
    };
    let sticky = atom(b"_NET_WM_STATE_STICKY").unwrap_or(0);
    let skip_taskbar = atom(b"_NET_WM_STATE_SKIP_TASKBAR").unwrap_or(0);
    let skip_pager = atom(b"_NET_WM_STATE_SKIP_PAGER").unwrap_or(0);

    let action_above: u32 = if always_on_top { 1 } else { 0 }; // 1 = _NET_WM_STATE_ADD, 0 = REMOVE

    let send_state = |action: u32, a1: u32, a2: u32| {
        if a1 == 0 && a2 == 0 {
            return;
        }
        let event = ClientMessageEvent {
            response_type: CLIENT_MESSAGE_EVENT,
            format: 32,
            sequence: 0,
            window: window_id,
            type_: net_wm_state,
            data: [action, a1, a2, 1, 0].into(),
        };
        let _ = conn.send_event(
            false,
            root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        );
    };

    send_state(action_above, above, sticky);
    send_state(1, skip_taskbar, skip_pager);
    let _ = conn.flush();
    debug!(
        "Applied X11 EWMH floating state (always_on_top={always_on_top}) to window 0x{window_id:x}"
    );
}
