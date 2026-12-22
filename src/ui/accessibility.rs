//! Speaks keyboard focus moves inside controls that draw their own items, and moves the focus
//! between the controls of windows that are not dialogs.
//!
//! The toolbar, popup menus and picker rows are pictures in one window, so a screen reader sees
//! no focus change when the user moves between them. A UI Automation notification hands it the
//! text to speak. It needs no element for each item: the provider that Windows has for the
//! window sends it, so nothing of ours can be asked questions after a menu is gone.

use windows::Win32::Foundation::{HWND, WPARAM};
use windows::Win32::UI::Accessibility::{
    NotificationKind_Other, NotificationProcessing_ImportantMostRecent, UiaClientsAreListening,
    UiaHostProviderFromHwnd, UiaRaiseNotificationEvent,
};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    GetNextDlgTabItem, SendMessageW, UIS_CLEAR, UISF_HIDEFOCUS, WM_CHANGEUISTATE,
};
use windows::core::BSTR;

/// Does for `window` what a dialog does for Tab, or for Shift+Tab with `backwards`: moves the
/// focus on from the child `from`, and lets the controls show their focus rectangles, which stay
/// hidden until then. A multi-line text box would keep the key to itself in a real dialog.
pub fn focus_next_control(window: HWND, from: HWND, backwards: bool) -> Option<HWND> {
    let from = (from != window).then_some(from);
    unsafe {
        let next = GetNextDlgTabItem(window, from, backwards).ok()?;
        let show_focus = WPARAM((UISF_HIDEFOCUS << 16 | UIS_CLEAR) as usize);
        SendMessageW(window, WM_CHANGEUISTATE, Some(show_focus), None);
        let _ = SetFocus(Some(next));
        Some(next)
    }
}

/// Joins the parts of an item's description that are not empty.
pub fn spoken_text(parts: &[&str]) -> String {
    let parts: Vec<&str> = parts.iter().copied().filter(|p| !p.is_empty()).collect();
    parts.join(", ")
}

/// Speaks `text` in place of an earlier announcement that is still being spoken. Only call this
/// for a move made with the keyboard, and with no `RefCell` borrowed: UI Automation can call
/// back into the window procedure. `window` is the one with the keyboard focus or its parent,
/// because screen readers ignore other windows. Without a listener `text` is not even built.
pub fn announce(window: HWND, text: impl FnOnce() -> String) {
    #[cfg(test)]
    if testing::is_recording() {
        testing::record(window, text());
        return;
    }
    unsafe {
        if !UiaClientsAreListening().as_bool() {
            return;
        }
        let text = BSTR::from(text());
        // Fails for a window that has been destroyed.
        if let Ok(provider) = UiaHostProviderFromHwnd(window) {
            let _ = UiaRaiseNotificationEvent(
                &provider,
                NotificationKind_Other,
                NotificationProcessing_ImportantMostRecent,
                &text,
                &BSTR::from("LightCommander.Focus"),
            );
        }
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::HWND;
    use std::cell::RefCell;

    type Listener = Box<dyn FnMut(HWND, String)>;

    thread_local! {
        static LISTENER: RefCell<Option<Listener>> = const { RefCell::new(None) };
    }

    /// Ends the listening when it is dropped.
    pub(crate) struct Listening;

    impl Drop for Listening {
        fn drop(&mut self) {
            LISTENER.set(None);
        }
    }

    /// Sends the announcements of this thread to `listener` and not to UI Automation.
    #[must_use]
    pub(crate) fn listen(listener: impl FnMut(HWND, String) + 'static) -> Listening {
        LISTENER.set(Some(Box::new(listener)));
        Listening
    }

    pub(super) fn is_recording() -> bool {
        LISTENER.with_borrow(|l| l.is_some())
    }

    pub(super) fn record(window: HWND, text: String) {
        LISTENER.with_borrow_mut(|l| l.as_mut().unwrap()(window, text));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoCreateInstance,
        CoInitializeEx, CoUninitialize,
    };
    use windows::Win32::UI::Accessibility::{
        CUIAutomation8, IUIAutomation5, IUIAutomationElement,
        IUIAutomationNotificationEventHandler, IUIAutomationNotificationEventHandler_Impl,
        NotificationKind, NotificationProcessing, TreeScope_Element,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, MSG, PostMessageW, WM_APP,
        WS_POPUP,
    };
    use windows::core::{Ref, implement, w};

    #[test]
    fn spoken_text_leaves_out_empty_parts() {
        assert_eq!(spoken_text(&["Name", "", "Ctrl+X"]), "Name, Ctrl+X");
        assert_eq!(spoken_text(&["", ""]), "");
    }

    #[implement(IUIAutomationNotificationEventHandler)]
    struct Heard(mpsc::Sender<String>);

    impl IUIAutomationNotificationEventHandler_Impl for Heard_Impl {
        fn HandleNotificationEvent(
            &self,
            _sender: Ref<IUIAutomationElement>,
            _kind: NotificationKind,
            _processing: NotificationProcessing,
            text: &BSTR,
            _activity: &BSTR,
        ) -> windows::core::Result<()> {
            let _ = self.0.send(text.to_string());
            Ok(())
        }
    }

    /// Announces from a window on a thread of its own to a real UI Automation client, which
    /// listens to that window only.
    #[test]
    fn a_ui_automation_client_hears_an_announcement_until_the_window_is_gone() {
        const SPEAK: u32 = WM_APP + 1;
        const FINISH: u32 = WM_APP + 2;
        let (send_hwnd, hwnd) = mpsc::channel();
        let window = std::thread::spawn(move || unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).unwrap();
            let hwnd = CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("LightCommander announcement test"),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            send_hwnd.send(hwnd.0 as isize).unwrap();
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                match msg.message {
                    SPEAK => announce(hwnd, || "Sort by, submenu".to_string()),
                    FINISH => break,
                    _ => {
                        DispatchMessageW(&msg);
                    }
                }
            }
            DestroyWindow(hwnd).unwrap();
            announce(hwnd, || "Too late".to_string());
            CoUninitialize();
        });

        let hwnd = hwnd.recv().unwrap();
        // The client needs the multithreaded apartment, so it gets a thread of its own too.
        let client = std::thread::spawn(move || unsafe {
            let hwnd = HWND(hwnd as *mut _);
            let (send_text, text) = mpsc::channel();
            CoInitializeEx(None, COINIT_MULTITHREADED).unwrap();
            {
                let uia: IUIAutomation5 =
                    CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).unwrap();
                let element = uia.ElementFromHandle(hwnd).unwrap();
                let handler: IUIAutomationNotificationEventHandler = Heard(send_text).into();
                uia.AddNotificationEventHandler(&element, TreeScope_Element, None, &handler)
                    .unwrap();
                PostMessageW(Some(hwnd), SPEAK, WPARAM(0), LPARAM(0)).unwrap();
                let heard = text.recv_timeout(Duration::from_secs(20));
                assert_eq!(heard.as_deref(), Ok("Sort by, submenu"));

                PostMessageW(Some(hwnd), FINISH, WPARAM(0), LPARAM(0)).unwrap();
                window.join().unwrap();
                assert!(text.recv_timeout(Duration::from_millis(300)).is_err());
                let _ = uia.RemoveAllEventHandlers();
            }
            CoUninitialize();
        });
        client.join().unwrap();
    }
}
