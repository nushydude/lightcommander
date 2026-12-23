//! Offering to open the folder whose path was copied to the clipboard.

use super::*;
use crate::shell::clipboard::{clipboard_is_ours, clipboard_number};

impl WindowInner {
    /// The user came back from another program. Looks at each clipboard content once, and never
    /// at what this app copied itself.
    pub(super) fn check_clipboard_for_folder(&mut self) {
        if !self.settings.offer_clipboard_folder {
            return;
        }
        let number = clipboard_number();
        if self.clipboard_checked == number {
            return;
        }
        self.clipboard_checked = number;
        self.clipboard_offer = None;
        if !clipboard_is_ours() {
            self.jobs.request_clipboard_folder();
        }
    }

    /// `number` names the clipboard content that held the path of `folder`.
    pub(super) fn handle_clipboard_folder(&mut self, folder: WidePath, number: u32) {
        if !self.settings.offer_clipboard_folder || number != clipboard_number() {
            return;
        }
        // Programs that deliver their text late change the number when it is read.
        self.clipboard_checked = number;
        let is_shown = self
            .active_tab()
            .visible_location()
            .as_fs_path()
            .is_some_and(|p| eq_ignore_ascii_case_u16(p.as_slice(), folder.as_slice()));
        if !is_shown {
            self.set_clipboard_offer(Some(folder));
        }
    }

    pub(super) fn set_clipboard_offer(&mut self, folder: Option<WidePath>) {
        if self.clipboard_offer == folder {
            return;
        }
        self.clipboard_offer = folder;
        self.layout_children();
        self.pending_sync.repaint_main = true;
    }

    /// The label of the button in the status bar. An offer goes before the files of a transfer.
    pub(super) fn status_action_text(&self) -> Option<String> {
        match self.clipboard_offer {
            Some(ref folder) => Some(format!("Open \"{}\"", folder.display_name())),
            None => self.status_action_label.clone(),
        }
    }

    pub(super) fn run_status_action(&mut self) {
        if let Some(folder) = self.clipboard_offer.take() {
            self.open_tab(Location::FsPath(folder), true);
        } else {
            self.execute_command(Command::ShowLastTransferFiles);
        }
    }
}
