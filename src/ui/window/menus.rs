//! Menus: their command IDs, how each one is filled, and what each command does.

use super::*;

const IDM_BASE_ELIDED: u32 = 10_000;
const IDM_BASE_TAB: u32 = 11_000;
const IDM_SORT_NAME: u32 = 12_001;
const IDM_SORT_DATE: u32 = 12_002;
const IDM_SORT_TYPE: u32 = 12_003;
const IDM_SORT_SIZE: u32 = 12_004;
const IDM_SORT_ASC: u32 = 12_005;
const IDM_SORT_DESC: u32 = 12_006;
const IDM_SORT_REMEMBER: u32 = 12_007;
const IDM_SORT_RESET: u32 = 12_008;
const IDM_SORT_FOLDER: u32 = 12_009;
const IDM_SORT_CREATED: u32 = 12_010;
const IDM_SORT_ACCESSED: u32 = 12_011;
const IDM_SORT_ATTRS: u32 = 12_012;
const IDM_SORT_EXT: u32 = 12_013;
const IDM_COL_SIZE_ONE: u32 = 12_501;
const IDM_COL_SIZE_ALL: u32 = 12_502;
const IDM_COL_MORE: u32 = 12_503;
const IDM_COL_TOGGLE_BASE: u32 = 12_600;
const IDM_VIEW_NAVPANE: u32 = 12_101;
const IDM_VIEW_HIDDEN: u32 = 12_102;
const IDM_VIEW_COMPACT: u32 = 12_103;
const IDM_VIEW_DETAILS: u32 = 12_104;
const IDM_VIEW_LIST: u32 = 12_105;
const IDM_VIEW_SMALL: u32 = 12_106;
const IDM_VIEW_THUMBS: u32 = 12_107;
const IDM_CMD_EJECT: u32 = 12_257;
const IDM_CMD_NEWFOLDER: u32 = 12_201;
const IDM_CMD_CUT: u32 = 12_202;
const IDM_CMD_COPY: u32 = 12_203;
const IDM_CMD_PASTE: u32 = 12_204;
const IDM_CMD_RENAME: u32 = 12_205;
const IDM_CMD_DELETE: u32 = 12_206;
const IDM_CMD_REFRESH: u32 = 12_207;
const IDM_CMD_FORWARD: u32 = 12_208;
pub(super) const IDM_CMD_OPEN: u32 = 12_209;
pub(super) const IDM_CMD_OPEN_TAB: u32 = 12_210;
pub(super) const IDM_CMD_OPEN_WIN: u32 = 12_211;
const IDM_CMD_PIN: u32 = 12_212;
const IDM_CMD_COPYPATH: u32 = 12_213;
const IDM_CMD_PROPS: u32 = 12_214;
const IDM_CMD_PIN_FOCUSED: u32 = 12_215;
const IDM_CMD_EVERYTHING: u32 = 12_216;
const IDM_CMD_EV_CHOOSE: u32 = 12_217;
const IDM_CMD_EV_AUTO: u32 = 12_218;
const IDM_CMD_EV_DISABLE: u32 = 12_219;
const IDM_CMD_CLEAR_FILTER: u32 = 12_220;
const IDM_CMD_ABOUT: u32 = 12_221;
const IDM_CMD_LIGHTPAD: u32 = 12_222;
const IDM_CMD_LIGHTFRAME: u32 = 12_223;
const IDM_CMD_LP_CONFIG: u32 = 12_224;
const IDM_CMD_LF_CONFIG: u32 = 12_225;
const IDM_CMD_LP_AUTO: u32 = 12_226;
const IDM_CMD_LP_CHOOSE: u32 = 12_227;
const IDM_CMD_LP_DISABLE: u32 = 12_228;
const IDM_CMD_LF_AUTO: u32 = 12_229;
const IDM_CMD_LF_CHOOSE: u32 = 12_230;
const IDM_CMD_LF_DISABLE: u32 = 12_231;
const IDM_CMD_UPDATE_CHECK: u32 = 12_240;
const IDM_CMD_UPDATE_INSTALL: u32 = 12_241;
const IDM_CMD_CHANNEL_STABLE: u32 = 12_242;
const IDM_CMD_CHANNEL_PREVIEW: u32 = 12_243;
const IDM_CMD_MOVE_TO: u32 = 12_250;
const IDM_CMD_COPY_TO: u32 = 12_251;
const IDM_CMD_OPEN_WITH: u32 = 12_252;
const IDM_CMD_COPY_REL_PATH: u32 = 12_253;
const IDM_CMD_OPEN_TERMINAL: u32 = 12_254;
const IDM_CMD_SHOW_EXPLORER: u32 = 12_255;
const IDM_CMD_DEFAULT_EXPLORER: u32 = 12_256;
const IDM_CMD_COMMAND_PALETTE: u32 = 12_258;
const IDM_FILTER_SUBFOLDERS: u32 = 12_260;
const IDM_FILTER_REGEX: u32 = 12_261;
const IDM_FILTER_EVERYTHING_IDX: u32 = 12_262;
const IDM_CMD_OPEN_FILE_LOCATION: u32 = 12_263;
const IDM_PIN_OPEN: u32 = 12_301;
const IDM_PIN_OPEN_TAB: u32 = 12_302;
const IDM_PIN_REMOVE: u32 = 12_303;
const IDM_PIN_MOVE_UP: u32 = 12_304;
const IDM_PIN_MOVE_DOWN: u32 = 12_305;
const IDM_TREE_OPEN: u32 = 12_310;
const IDM_TREE_OPEN_TAB: u32 = 12_311;
const IDM_TREE_OPEN_WIN: u32 = 12_312;
const IDM_TREE_PIN_TOGGLE: u32 = 12_313;
pub(super) const IDM_TREE_LIGHTFRAME: u32 = 12_314;
pub(super) const IDM_TREE_PROPS: u32 = 12_315;
pub(super) const IDM_TREE_COPY_PATH: u32 = 12_316;
pub(super) const IDM_TREE_OPEN_TERMINAL: u32 = 12_317;
pub(super) const IDM_TREE_SHOW_EXPLORER: u32 = 12_318;
pub(super) const IDM_TREE_EVERYTHING: u32 = 12_319;
const IDM_TREE_EMPTY_RECYCLE: u32 = 12_320;
const IDM_CMD_RECYCLE_RESTORE: u32 = 12_321;
const IDM_CMD_RECYCLE_RESTORE_ALL: u32 = 12_322;
const IDM_CMD_RECYCLE_DELETE: u32 = 12_323;
const IDM_CMD_RECYCLE_EMPTY: u32 = 12_324;
const IDM_CMD_QUICKLOOK: u32 = 12_325;
const IDM_CMD_COMPRESS_ZIP: u32 = 12_326;
const IDM_CMD_COMPRESS_7Z: u32 = 12_327;
const IDM_CMD_EXTRACT_HERE: u32 = 12_328;
const IDM_CMD_EXTRACT_SUBFOLDER: u32 = 12_329;
const IDM_CMD_EXTRACT_TO: u32 = 12_330;
const IDM_CMD_WIN_PROPS: u32 = 12_331;
const IDM_CMD_SHELL_MORE: u32 = 12_332;
pub(super) const IDM_CMD_RUN_AS_ADMIN: u32 = 12_333;
const IDM_CMD_NEW_TEXT_FILE: u32 = 12_334;
const IDM_CMD_CREATE_SHORTCUT: u32 = 12_335;
const IDM_CMD_PASTE_INTO: u32 = 12_336;
const IDM_CMD_PASTE_SHORTCUT: u32 = 12_337;
const IDM_CMD_DISCONNECT_DRIVE: u32 = 12_338;
const IDM_CMD_COPY_NAMES: u32 = 12_339;
const IDM_CMD_QUICK_DUPLICATE: u32 = 12_340;
const IDM_CMD_UNDO: u32 = 12_341;
const IDM_CMD_REDO: u32 = 12_342;
const IDM_VIEW_PROTECTED_OS: u32 = 12_343;
const IDM_VIEW_SYNC_TREE: u32 = 12_344;
const IDM_VIEW_CONFIRM_RECYCLE: u32 = 12_345;
const IDM_VIEW_REOPEN_TABS: u32 = 12_346;
const IDM_CMD_FOLDER_SIZES: u32 = 12_347;
const IDM_CMD_INVERT_SEL: u32 = 12_348;
const IDM_CMD_SELECT_PATTERN: u32 = 12_349;
const IDM_CMD_MULTI_RENAME: u32 = 12_350;
const IDM_CMD_RECYCLE_BIN_PROPS: u32 = 12_351;
pub(super) const IDM_CMD_RUN: u32 = 12_352;
const IDM_VIEW_CLIPBOARD_FOLDER: u32 = 12_353;
const IDM_TAB_DUPLICATE: u32 = 12_401;
const IDM_TAB_CLOSE: u32 = 12_402;
const IDM_TAB_CLOSE_OTHERS: u32 = 12_403;
const IDM_TAB_CLOSE_RIGHT: u32 = 12_404;
const IDM_TAB_REOPEN: u32 = 12_405;
const IDM_TAB_COPY_PATH: u32 = 12_406;
const IDM_BREAD_OPEN_TAB: u32 = 12_410;
const IDM_BREAD_COPY_PATH: u32 = 12_411;
const IDM_BREAD_OPEN_TERMINAL: u32 = 12_412;
pub(super) const IDM_DRAG_COPY: u32 = 12_420;
pub(super) const IDM_DRAG_MOVE: u32 = 12_421;
pub(super) const IDM_DRAG_LINK: u32 = 12_422;
const IDM_RECENT_OP_BASE: u32 = 12_450;
const IDM_RECENT_OP_CLEAR: u32 = 12_479;
const IDM_BASE_BREAD_CHILD: u32 = 13_000;

#[derive(Clone)]
pub(super) enum PopupKind {
    Elided,
    TabOverflow,
    Sort,
    View,
    Filter,
    MoreOrList,
    EverythingConfig,
    LightPadConfig,
    LightFrameConfig,
    TreePin(usize),
    TreeNode(Location),
    TabContext(usize),
    BreadcrumbContext(Location),
    BreadcrumbChildren(Vec<Location>),
    ColumnHeader {
        clicked_col: Option<usize>,
        quick_cols: Vec<String>,
    },
    RightDrag(DropPayload),
}

impl WindowInner {
    pub(super) fn prepare_everything_menu(&mut self) {
        let items = vec![
            PopupMenuItem::new(IDM_CMD_EV_AUTO, "Auto-detect in Program Files")
                .checked(self.settings.everything_mode == EverythingMode::Auto)
                .into(),
            PopupMenuItem::new(IDM_CMD_EV_CHOOSE, "Locate Everything.exe…")
                .glyph(0xE8B7)
                .checked(self.settings.everything_mode == EverythingMode::Custom)
                .into(),
            PopupMenuItem::new(IDM_CMD_EV_DISABLE, "Disable Everything integration")
                .glyph(0xE711)
                .checked(self.settings.everything_mode == EverythingMode::Disabled)
                .into(),
        ];
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt,
            kind: PopupKind::EverythingConfig,
            pin_path: None,
        });
    }

    pub(super) fn prepare_companion_menu(&mut self, app: CompanionApp) {
        let (mode, auto_id, choose_id, disable_id, kind) = match app {
            CompanionApp::LightPad => (
                self.settings.lightpad_mode,
                IDM_CMD_LP_AUTO,
                IDM_CMD_LP_CHOOSE,
                IDM_CMD_LP_DISABLE,
                PopupKind::LightPadConfig,
            ),
            CompanionApp::LightFrame => (
                self.settings.lightframe_mode,
                IDM_CMD_LF_AUTO,
                IDM_CMD_LF_CHOOSE,
                IDM_CMD_LF_DISABLE,
                PopupKind::LightFrameConfig,
            ),
        };
        let label = app.display_name();
        let items = vec![
            PopupMenuItem::new(auto_id, format!("Auto-detect {label}"))
                .checked(mode == EverythingMode::Auto)
                .into(),
            PopupMenuItem::new(choose_id, format!("Locate {label} executable…"))
                .glyph(0xE8B7)
                .checked(mode == EverythingMode::Custom)
                .into(),
            PopupMenuItem::new(disable_id, format!("Disable {label} integration"))
                .glyph(0xE711)
                .checked(mode == EverythingMode::Disabled)
                .into(),
        ];
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt,
            kind,
            pin_path: None,
        });
    }

    pub(super) fn prepare_elided_breadcrumbs_menu(&mut self) {
        if self.chrome.elided_locations.is_empty() {
            return;
        }
        let items: Vec<PopupMenuEntry> = self
            .chrome
            .elided_locations
            .iter()
            .enumerate()
            .map(|(i, (label, _))| {
                PopupMenuItem::new(IDM_BASE_ELIDED + i as u32, label)
                    .glyph(0xE8B7)
                    .into()
            })
            .collect();
        let pt = client_pt_to_screen(
            self.hwnd,
            self.chrome.breadcrumb_box.left,
            self.chrome.breadcrumb_box.bottom,
        );
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt,
            kind: PopupKind::Elided,
            pin_path: None,
        });
    }

    pub(super) fn prepare_tab_overflow_menu(&mut self) {
        let items: Vec<PopupMenuEntry> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let label = format!(
                    "{} — {}",
                    t.visible_location().title_name(),
                    t.visible_location().edit_string()
                );
                PopupMenuItem::new(IDM_BASE_TAB + i as u32, label)
                    .glyph(0xE8B7)
                    .checked(i == self.active_tab)
                    .into()
            })
            .collect();
        let rect = self.chrome.tab_overflow_rect.unwrap_or_default();
        let pt = client_pt_to_screen(self.hwnd, rect.left, rect.bottom);
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt,
            kind: PopupKind::TabOverflow,
            pin_path: None,
        });
    }

    pub(super) fn prepare_sort_menu(&mut self) {
        let sort = self
            .active_tab()
            .committed
            .as_ref()
            .map(|c| c.sort)
            .unwrap_or(self.settings.default_sort);
        let fs_path = self.active_tab().visible_location().as_fs_path().cloned();
        let has_fs = fs_path.is_some();
        let is_remembered = fs_path
            .as_ref()
            .is_some_and(|wp| get_folder_sort(&self.settings, wp).is_some());
        let is_recursive = self.active_tab().is_showing_search_results();
        let active_cols = self.settings.effective_details_columns();
        let has_created = active_cols
            .iter()
            .any(|c| c.eq_ignore_ascii_case(COL_DATE_CREATED));
        let has_accessed = active_cols
            .iter()
            .any(|c| c.eq_ignore_ascii_case(COL_DATE_ACCESSED));
        let has_attrs = active_cols
            .iter()
            .any(|c| c.eq_ignore_ascii_case(COL_ATTRIBUTES));
        let has_ext = active_cols
            .iter()
            .any(|c| c.eq_ignore_ascii_case(COL_EXTENSION));
        let mut items = vec![
            PopupMenuItem::new(IDM_SORT_NAME, "Name")
                .checked(sort.column == SortColumn::Name)
                .into(),
            PopupMenuItem::new(IDM_SORT_DATE, "Date modified")
                .checked(sort.column == SortColumn::DateModified)
                .into(),
            PopupMenuItem::new(IDM_SORT_TYPE, "Type")
                .checked(sort.column == SortColumn::Type)
                .into(),
            PopupMenuItem::new(IDM_SORT_SIZE, "Size")
                .checked(sort.column == SortColumn::Size)
                .into(),
        ];
        if has_created {
            items.push(
                PopupMenuItem::new(IDM_SORT_CREATED, "Date created")
                    .checked(sort.column == SortColumn::DateCreated)
                    .into(),
            );
        }
        if has_accessed {
            items.push(
                PopupMenuItem::new(IDM_SORT_ACCESSED, "Date accessed")
                    .checked(sort.column == SortColumn::DateAccessed)
                    .into(),
            );
        }
        if has_attrs {
            items.push(
                PopupMenuItem::new(IDM_SORT_ATTRS, "Attributes")
                    .checked(sort.column == SortColumn::Attributes)
                    .into(),
            );
        }
        if has_ext {
            items.push(
                PopupMenuItem::new(IDM_SORT_EXT, "File extension")
                    .checked(sort.column == SortColumn::Extension)
                    .into(),
            );
        }
        if is_recursive {
            items.push(
                PopupMenuItem::new(IDM_SORT_FOLDER, "Folder")
                    .checked(sort.column == SortColumn::Folder)
                    .into(),
            );
        }
        items.extend([
            PopupMenuEntry::separator(),
            PopupMenuItem::new(IDM_SORT_ASC, "Ascending")
                .checked(sort.direction == SortDirection::Ascending)
                .into(),
            PopupMenuItem::new(IDM_SORT_DESC, "Descending")
                .checked(sort.direction == SortDirection::Descending)
                .into(),
            PopupMenuEntry::separator(),
            PopupMenuItem::new(IDM_SORT_REMEMBER, "Remember sort for this folder")
                .checked(is_remembered)
                .enabled(has_fs && sort.column != SortColumn::Folder)
                .into(),
            PopupMenuItem::new(IDM_SORT_RESET, "Reset folder sort to default")
                .enabled(has_fs && is_remembered)
                .into(),
        ]);
        let pt = button_menu_pt(self.hwnd, &self.chrome, ChromeTarget::CmdSort);
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt,
            kind: PopupKind::Sort,
            pin_path: None,
        });
    }

    fn view_mode_menu_items(&self) -> Vec<PopupMenuEntry> {
        let mode = self.settings.view_mode;
        vec![
            PopupMenuItem::new(IDM_VIEW_DETAILS, "Details")
                .checked(mode == FolderViewMode::Detailed)
                .into(),
            PopupMenuItem::new(IDM_VIEW_LIST, "List")
                .checked(mode == FolderViewMode::List)
                .into(),
            PopupMenuItem::new(IDM_VIEW_SMALL, "Small icons")
                .checked(mode == FolderViewMode::SmallIcons)
                .into(),
            PopupMenuItem::new(IDM_VIEW_THUMBS, "Thumbnails")
                .checked(mode == FolderViewMode::Thumbnails)
                .into(),
            PopupMenuEntry::separator(),
        ]
    }

    fn build_sort_submenu(&self, is_recycle_bin: bool) -> PopupMenuEntry {
        let sort = self
            .active_tab()
            .committed
            .as_ref()
            .map(|c| c.sort)
            .unwrap_or(self.settings.default_sort);
        let is_recursive = self.active_tab().is_showing_search_results();
        let active_cols = self.settings.effective_details_columns();
        let mut children: Vec<PopupMenuEntry> = vec![
            PopupMenuItem::new(IDM_SORT_NAME, "Name")
                .checked(sort.column == SortColumn::Name)
                .into(),
            PopupMenuItem::new(
                IDM_SORT_DATE,
                if is_recycle_bin {
                    "Date deleted"
                } else {
                    "Date modified"
                },
            )
            .checked(sort.column == SortColumn::DateModified)
            .into(),
            PopupMenuItem::new(IDM_SORT_TYPE, "Type")
                .checked(sort.column == SortColumn::Type)
                .into(),
            PopupMenuItem::new(IDM_SORT_SIZE, "Size")
                .checked(sort.column == SortColumn::Size)
                .into(),
        ];
        if active_cols
            .iter()
            .any(|c| c.eq_ignore_ascii_case(COL_DATE_CREATED))
        {
            children.push(
                PopupMenuItem::new(IDM_SORT_CREATED, "Date created")
                    .checked(sort.column == SortColumn::DateCreated)
                    .into(),
            );
        }
        if active_cols
            .iter()
            .any(|c| c.eq_ignore_ascii_case(COL_DATE_ACCESSED))
        {
            children.push(
                PopupMenuItem::new(IDM_SORT_ACCESSED, "Date accessed")
                    .checked(sort.column == SortColumn::DateAccessed)
                    .into(),
            );
        }
        if active_cols
            .iter()
            .any(|c| c.eq_ignore_ascii_case(COL_ATTRIBUTES))
        {
            children.push(
                PopupMenuItem::new(IDM_SORT_ATTRS, "Attributes")
                    .checked(sort.column == SortColumn::Attributes)
                    .into(),
            );
        }
        if active_cols
            .iter()
            .any(|c| c.eq_ignore_ascii_case(COL_EXTENSION))
        {
            children.push(
                PopupMenuItem::new(IDM_SORT_EXT, "File extension")
                    .checked(sort.column == SortColumn::Extension)
                    .into(),
            );
        }
        if is_recursive || is_recycle_bin {
            children.push(
                PopupMenuItem::new(
                    IDM_SORT_FOLDER,
                    if is_recycle_bin {
                        "Original location"
                    } else {
                        "Folder"
                    },
                )
                .checked(sort.column == SortColumn::Folder)
                .into(),
            );
        }
        children.extend([
            PopupMenuEntry::separator(),
            PopupMenuItem::new(IDM_SORT_ASC, "Ascending")
                .checked(sort.direction == SortDirection::Ascending)
                .into(),
            PopupMenuItem::new(IDM_SORT_DESC, "Descending")
                .checked(sort.direction == SortDirection::Descending)
                .into(),
        ]);
        PopupSubmenu::new("Sort by", children).glyph(0xE8CB).into()
    }

    fn build_view_submenu(&self, include_visibility: bool) -> PopupMenuEntry {
        let mut children = self.view_mode_menu_items();
        children.push(
            PopupMenuItem::new(IDM_VIEW_COMPACT, "Compact rows")
                .checked(self.settings.compact_rows)
                .into(),
        );
        if include_visibility {
            children.push(PopupMenuEntry::separator());
            children.push(
                PopupMenuItem::new(IDM_VIEW_HIDDEN, "Show hidden items\tCtrl+H")
                    .checked(self.settings.show_hidden)
                    .into(),
            );
            children.push(
                PopupMenuItem::new(IDM_VIEW_PROTECTED_OS, "Show protected OS files")
                    .checked(self.settings.show_protected_system)
                    .into(),
            );
        }
        PopupSubmenu::new("View", children).glyph(0xE8A9).into()
    }

    pub(super) fn prepare_view_menu(&mut self) {
        let sort = self
            .active_tab()
            .committed
            .as_ref()
            .map(|c| c.sort)
            .unwrap_or(self.settings.default_sort);
        let fs_path = self.active_tab().visible_location().as_fs_path().cloned();
        let has_fs = fs_path.is_some();
        let is_remembered = fs_path
            .as_ref()
            .is_some_and(|wp| get_folder_sort(&self.settings, wp).is_some());
        let mut items = self.view_mode_menu_items();
        items.extend([
            PopupMenuItem::new(IDM_VIEW_NAVPANE, "Navigation pane\tAlt+N")
                .checked(self.settings.nav_pane_visible)
                .into(),
            PopupMenuItem::new(IDM_VIEW_SYNC_TREE, "Sync tree to current folder")
                .checked(self.settings.sync_tree_to_folder)
                .into(),
            PopupMenuItem::new(IDM_VIEW_HIDDEN, "Show hidden items\tCtrl+H")
                .checked(self.settings.show_hidden)
                .into(),
            PopupMenuItem::new(IDM_VIEW_PROTECTED_OS, "Show protected OS files")
                .checked(self.settings.show_protected_system)
                .into(),
            PopupMenuItem::new(IDM_VIEW_COMPACT, "Compact rows")
                .checked(self.settings.compact_rows)
                .into(),
        ]);
        if has_fs && sort.column != SortColumn::Folder {
            items.push(PopupMenuEntry::separator());
            items.push(
                PopupMenuItem::new(IDM_SORT_REMEMBER, "Remember sort for this folder")
                    .checked(is_remembered)
                    .into(),
            );
            if is_remembered {
                items.push(
                    PopupMenuItem::new(IDM_SORT_RESET, "Reset folder sort to default").into(),
                );
            }
        }
        let pt = button_menu_pt(self.hwnd, &self.chrome, ChromeTarget::CmdView);
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt,
            kind: PopupKind::View,
            pin_path: None,
        });
    }

    pub(super) fn prepare_filter_menu(&mut self) {
        let elig = self.active_eligibility(has_clipboard_files());
        let can_ev = elig.can_open_in_everything && self.is_everything_available();
        let has_filter = !self.active_tab().saved_filter.is_empty();
        let search_subfolders = self.active_tab().search_subfolders;
        let search_regex = self.active_tab().search_regex;
        let ev_enabled = self.settings.everything_mode != EverythingMode::Disabled;
        let use_ev_index = self.settings.search_use_everything_index && ev_enabled;
        let ev_icon = if can_ev { self.everything_icon() } else { None };
        let mut items = vec![
            PopupMenuItem::new(IDM_FILTER_SUBFOLDERS, "Include subfolders\tAlt+S")
                .checked(search_subfolders)
                .into(),
            PopupMenuItem::new(IDM_FILTER_REGEX, "Use regular expressions\tAlt+R")
                .checked(search_regex)
                .into(),
        ];
        if ev_enabled {
            items.push(
                PopupMenuItem::new(IDM_FILTER_EVERYTHING_IDX, "Use Everything index")
                    .checked(use_ev_index)
                    .into(),
            );
        }
        if can_ev {
            items.push(PopupMenuEntry::separator());
            items.push(
                PopupMenuItem::new(
                    IDM_CMD_EVERYTHING,
                    "Open this folder in Everything\tCtrl+Shift+F",
                )
                .app_icon(ev_icon, 0xE721)
                .into(),
            );
        }
        if has_filter {
            items.push(PopupMenuEntry::separator());
            items.push(
                PopupMenuItem::new(IDM_CMD_CLEAR_FILTER, "Clear filter\tEsc")
                    .glyph(0xE711)
                    .into(),
            );
        }
        let r = self
            .chrome
            .filter_menu_rect
            .unwrap_or(self.chrome.filter_box);
        let pt = client_pt_to_screen(self.hwnd, r.left, r.bottom);
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt,
            kind: PopupKind::Filter,
            pin_path: None,
        });
    }

    pub(super) fn prepare_more_menu(&mut self) {
        let elig = self.active_eligibility(has_clipboard_files());
        let ov = self.chrome.overflow.clone();
        let is_pinned = self
            .active_tab()
            .visible_location()
            .as_fs_path()
            .is_some_and(|wp| {
                let s = wp.to_string_lossy();
                self.settings
                    .pins
                    .iter()
                    .any(|p| p.path.eq_ignore_ascii_case(&s))
            });
        let has_fs = self.active_tab().visible_location().as_fs_path().is_some();
        let ev_avail = self.is_everything_available();
        let ev_icon = if has_fs && ev_avail {
            self.everything_icon()
        } else {
            None
        };
        let lp_icon = self.companion_icon(CompanionApp::LightPad);
        let lf_icon = self.companion_icon(CompanionApp::LightFrame);

        let mut items = Vec::new();
        if ov.refresh_in_more && elig.can_refresh {
            items.push(
                PopupMenuItem::new(IDM_CMD_REFRESH, "Refresh\tF5")
                    .glyph(0xE72C)
                    .into(),
            );
        }
        if ov.forward_in_more && elig.can_forward {
            items.push(
                PopupMenuItem::new(IDM_CMD_FORWARD, "Forward\tAlt+Right")
                    .glyph(0xE72A)
                    .into(),
            );
        }
        if ov.sort_in_more {
            items.push(self.build_sort_submenu(matches!(
                self.active_tab().visible_location(),
                Location::RecycleBin
            )));
        }
        if ov.view_in_more {
            items.push(self.build_view_submenu(true));
        }
        if ov.rename_in_more && elig.can_rename {
            items.push(
                PopupMenuItem::new(IDM_CMD_RENAME, "Rename\tF2")
                    .glyph(0xE8AC)
                    .into(),
            );
        }
        if ov.delete_in_more && elig.can_delete {
            items.push(
                PopupMenuItem::new(IDM_CMD_DELETE, "Delete\tDel")
                    .glyph(0xE74D)
                    .tone(MenuTone::Danger)
                    .into(),
            );
        }
        if ov.cut_in_more && elig.can_cut {
            items.push(
                PopupMenuItem::new(IDM_CMD_CUT, "Cut\tCtrl+X")
                    .glyph(0xE8C6)
                    .into(),
            );
        }
        if ov.copy_in_more && elig.can_copy {
            items.push(
                PopupMenuItem::new(IDM_CMD_COPY, "Copy\tCtrl+C")
                    .glyph(0xE8C8)
                    .into(),
            );
        }
        if ov.paste_in_more && has_fs {
            items.push(
                PopupMenuItem::new(IDM_CMD_PASTE, "Paste\tCtrl+V")
                    .glyph(0xE77F)
                    .enabled(elig.can_paste)
                    .into(),
            );
        }
        items.push(PopupMenuEntry::separator());
        if let Some(undo_lbl) = self.undo_stack.peek_undo_label() {
            items.push(
                PopupMenuItem::new(IDM_CMD_UNDO, format!("Undo {undo_lbl}\tCtrl+Z"))
                    .glyph(0xE7A7)
                    .into(),
            );
        }
        if let Some(redo_lbl) = self.undo_stack.peek_redo_label() {
            items.push(
                PopupMenuItem::new(IDM_CMD_REDO, format!("Redo {redo_lbl}\tCtrl+Y"))
                    .glyph(0xE7A6)
                    .into(),
            );
        }
        if elig.can_copy_as_path {
            items.push(
                PopupMenuItem::new(IDM_CMD_COPYPATH, "Copy as path\tCtrl+Shift+C")
                    .glyph(0xE71B)
                    .into(),
            );
        }
        if has_fs {
            items.push(
                if is_pinned {
                    PopupMenuItem::new(IDM_CMD_PIN, "Unpin current folder").glyph(0xE77A)
                } else {
                    PopupMenuItem::new(IDM_CMD_PIN, "Pin current folder")
                        .glyph(0xE718)
                        .tone(MenuTone::Warm)
                }
                .into(),
            );
            items.push(
                PopupMenuItem::new(
                    IDM_CMD_FOLDER_SIZES,
                    "Calculate folder sizes\tAlt+Shift+Enter",
                )
                .glyph(0xE9F9)
                .into(),
            );
            items.push(
                PopupMenuItem::new(IDM_CMD_SELECT_PATTERN, "Select by pattern…\tNum +")
                    .glyph(0xE762)
                    .into(),
            );
            items.push(
                PopupMenuItem::new(IDM_CMD_INVERT_SEL, "Invert selection\tCtrl+Shift+I")
                    .glyph(0xE8B3)
                    .into(),
            );
        }
        if elig.can_properties {
            items.push(
                PopupMenuItem::new(IDM_CMD_PROPS, "Properties\tAlt+Enter")
                    .glyph(0xE946)
                    .into(),
            );
        }
        items.push(PopupMenuEntry::separator());
        if has_fs && ev_avail {
            items.push(
                PopupMenuItem::new(
                    IDM_CMD_EVERYTHING,
                    "Open folder in Everything\tCtrl+Shift+F",
                )
                .app_icon(ev_icon, 0xE721)
                .into(),
            );
        }
        items.push(
            PopupMenuItem::new(IDM_CMD_EV_CHOOSE, "Everything settings…")
                .glyph(0xE713)
                .into(),
        );
        items.push(
            PopupMenuItem::new(IDM_CMD_LP_CONFIG, "LightPad settings…")
                .app_icon(lp_icon, 0xE713)
                .into(),
        );
        items.push(
            PopupMenuItem::new(IDM_CMD_LF_CONFIG, "LightFrame settings…")
                .app_icon(lf_icon, 0xE713)
                .into(),
        );
        items.push(PopupMenuEntry::separator());
        items.push(
            PopupMenuItem::new(IDM_VIEW_CONFIRM_RECYCLE, "Confirm Recycle Bin delete")
                .checked(self.settings.confirm_recycle_delete)
                .into(),
        );
        items.push(
            PopupMenuItem::new(IDM_VIEW_REOPEN_TABS, "Reopen previous tabs on startup")
                .checked(self.settings.reopen_previous_tabs)
                .into(),
        );
        items.push(
            PopupMenuItem::new(
                IDM_VIEW_CLIPBOARD_FOLDER,
                "Offer to open copied folder paths",
            )
            .checked(self.settings.offer_clipboard_folder)
            .into(),
        );
        let is_default_explorer = std::env::current_exe()
            .ok()
            .is_some_and(|exe| inspect_default_explorer_status(&exe).is_fully_registered());
        items.push(
            PopupMenuItem::new(IDM_CMD_DEFAULT_EXPLORER, "Default File Explorer…")
                .glyph(0xE8F4)
                .checked(is_default_explorer)
                .into(),
        );
        items.push(PopupMenuEntry::separator());
        if let Some(ref info) = self.available_update {
            items.push(
                PopupMenuItem::new(
                    IDM_CMD_UPDATE_INSTALL,
                    format!("Install update v{}…", info.version),
                )
                .glyph(0xE896)
                .tone(MenuTone::Accent)
                .default_action(true)
                .enabled(!self.installing_update)
                .into(),
            );
        }
        items.push(
            PopupMenuItem::new(IDM_CMD_UPDATE_CHECK, "Check for updates…")
                .glyph(0xE895)
                .enabled(!self.checking_update && !self.installing_update)
                .into(),
        );
        items.push(
            PopupMenuItem::new(IDM_CMD_CHANNEL_STABLE, "Update channel: Stable")
                .checked(self.settings.update_channel == UpdateChannel::Stable)
                .into(),
        );
        items.push(
            PopupMenuItem::new(IDM_CMD_CHANNEL_PREVIEW, "Update channel: Preview")
                .checked(self.settings.update_channel == UpdateChannel::Preview)
                .into(),
        );
        items.push(PopupMenuEntry::separator());
        {
            let mut recent_items: Vec<PopupMenuEntry> = Vec::new();
            if self.recent_ops.entries().is_empty() {
                recent_items.push(
                    PopupMenuItem::new(0, "No recent operations this session")
                        .enabled(false)
                        .into(),
                );
            } else {
                for (idx, rec) in self.recent_ops.entries().iter().take(10).enumerate() {
                    let glyph = if rec.has_issues { 0xE7BA } else { 0xE73E };
                    recent_items.push(
                        PopupMenuItem::new(IDM_RECENT_OP_BASE + idx as u32, rec.summary.clone())
                            .glyph(glyph)
                            .into(),
                    );
                }
                recent_items.push(PopupMenuEntry::separator());
                recent_items.push(
                    PopupMenuItem::new(IDM_RECENT_OP_CLEAR, "Clear session history")
                        .glyph(0xE74D)
                        .into(),
                );
            }
            items.push(
                PopupSubmenu::new("Recent operations", recent_items)
                    .glyph(0xE81C)
                    .into(),
            );
        }
        items.push(PopupMenuEntry::separator());
        items.push(
            PopupMenuItem::new(
                IDM_CMD_COMMAND_PALETTE,
                "Commands & shortcuts…\tCtrl+Shift+P",
            )
            .glyph(0xE756)
            .into(),
        );
        items.push(
            PopupMenuItem::new(IDM_CMD_ABOUT, "About LightCommander")
                .glyph(0xE946)
                .into(),
        );

        let pt = button_menu_pt(self.hwnd, &self.chrome, ChromeTarget::CmdMore);
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt,
            kind: PopupKind::MoreOrList,
            pin_path: None,
        });
    }

    pub(super) fn prepare_list_context_menu(&mut self, screen_pt: POINT) {
        let in_flight = self.in_flight_ops();
        let elig = CommandEligibility::compute_with_in_flight(
            self.active_tab(),
            has_clipboard_files(),
            &in_flight,
        );
        let sel_count = self
            .active_tab()
            .committed
            .as_ref()
            .map_or(0, |c| c.selected_keys.len());
        let has_sel = sel_count > 0;
        let focused_target = self.focused_row_target();
        let focused_is_dir = focused_target.as_ref().is_some_and(|(d, _)| *d);
        let focused_is_image = focused_target
            .as_ref()
            .is_some_and(|(d, p)| !d && is_lightframe_image_ext(&file_ext_lower(p)));
        let has_fs = self.active_tab().visible_location().as_fs_path().is_some();
        let lp_avail = self.is_companion_available(CompanionApp::LightPad);
        let lf_avail = self.is_companion_available(CompanionApp::LightFrame);
        let lp_icon = if lp_avail {
            self.companion_icon(CompanionApp::LightPad)
        } else {
            None
        };
        let lf_icon = if lf_avail {
            self.companion_icon(CompanionApp::LightFrame)
        } else {
            None
        };

        // Shift+Right-Click opens native Windows shell context menu directly on FS / Drive items.
        if is_key_down(VK_SHIFT.0 as i32) {
            let shell_paths = self.current_shell_menu_paths();
            if !shell_paths.is_empty() {
                self.deferred_ui = Some(DeferredUiAction::OpenShellMoreOptions {
                    paths: shell_paths,
                    pt: screen_pt,
                });
                return;
            }
        }

        let mut items = Vec::new();

        // Dedicated This PC branch (drives & This PC background — zero inapplicable FS actions).
        if matches!(self.active_tab().visible_location(), Location::ThisPc) {
            if has_sel
                && sel_count == 1
                && let Some((_, ref drive_path)) = focused_target
            {
                let drive_info = self
                    .drives
                    .iter()
                    .find(|d| same_drive_letter(drive_path, &d.root));
                let is_ejectable = drive_info.is_some_and(eject_allowed);
                let is_remote = drive_info.is_some_and(|d| d.drive_type == DRIVE_REMOTE);
                let is_pinned = self.is_path_pinned(drive_path);

                items.push(
                    PopupMenuItem::new(IDM_CMD_OPEN, "Open\tEnter")
                        .glyph(0xEDA2)
                        .tone(MenuTone::Accent)
                        .default_action(true)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_OPEN_TAB, "Open in new tab")
                        .glyph(0xE710)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_OPEN_WIN, "Open in new window")
                        .glyph(0xE8A7)
                        .into(),
                );
                items.push(PopupMenuEntry::separator());
                items.push(
                    if is_pinned {
                        PopupMenuItem::new(IDM_CMD_PIN_FOCUSED, "Remove from Pinned").glyph(0xE77A)
                    } else {
                        PopupMenuItem::new(IDM_CMD_PIN_FOCUSED, "Pin to sidebar")
                            .glyph(0xE718)
                            .tone(MenuTone::Warm)
                    }
                    .into(),
                );
                if is_ejectable {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_EJECT, "Eject")
                            .glyph(0xE8FB)
                            .into(),
                    );
                }
                if is_remote {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_DISCONNECT_DRIVE, "Disconnect network drive")
                            .glyph(0xE8CD)
                            .tone(MenuTone::Danger)
                            .into(),
                    );
                }
                items.push(PopupMenuEntry::separator());
                items.push(
                    PopupMenuItem::new(IDM_CMD_OPEN_TERMINAL, "Open terminal here")
                        .glyph(0xE756)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_COPYPATH, "Copy path\tCtrl+Shift+C")
                        .glyph(0xE71B)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_SHOW_EXPLORER, "Show in File Explorer")
                        .glyph(0xEC50)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_SHELL_MORE, "More options…")
                        .glyph(0xE712)
                        .into(),
                );
                items.push(PopupMenuEntry::separator());
                items.push(
                    PopupMenuItem::new(IDM_CMD_PROPS, "Properties\tAlt+Enter")
                        .glyph(0xE946)
                        .into(),
                );
            } else if has_sel {
                items.push(
                    PopupMenuItem::new(IDM_CMD_COPYPATH, "Copy paths\tCtrl+Shift+C")
                        .glyph(0xE71B)
                        .into(),
                );
            } else {
                items.push(
                    PopupMenuItem::new(IDM_CMD_REFRESH, "Refresh\tF5")
                        .glyph(0xE72C)
                        .enabled(elig.can_refresh)
                        .into(),
                );
            }
            self.deferred_ui = Some(DeferredUiAction::PopupMenu {
                items,
                pt: screen_pt,
                kind: PopupKind::MoreOrList,
                pin_path: None,
            });
            return;
        }

        if let Location::Archive { ref archive, .. } = *self.active_tab().visible_location() {
            let stem = archive_stem(archive);
            let archive_entry = self.focused_archive_entry();
            let entry_is_dir = archive_entry.as_ref().is_some_and(|(d, _, _)| *d);
            if has_sel {
                if sel_count == 1 {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_OPEN, "Open\tEnter")
                            .glyph(if entry_is_dir { 0xED25 } else { 0xE8E5 })
                            .tone(MenuTone::Accent)
                            .default_action(true)
                            .enabled(elig.can_open)
                            .into(),
                    );
                    if entry_is_dir {
                        items.push(
                            PopupMenuItem::new(IDM_CMD_OPEN_TAB, "Open folder in new tab")
                                .glyph(0xE710)
                                .into(),
                        );
                    } else {
                        items.push(
                            PopupMenuItem::new(IDM_CMD_QUICKLOOK, "Quick Look\tSpace")
                                .glyph(0xE890)
                                .into(),
                        );
                    }
                    items.push(PopupMenuEntry::separator());
                }
                items.push(
                    PopupMenuItem::new(IDM_CMD_COPY, "Copy\tCtrl+C")
                        .glyph(0xE8C8)
                        .into(),
                );
                let can_extract_arc =
                    !in_flight.blocks_selection(std::slice::from_ref(archive), false);
                let extract_children = vec![
                    PopupMenuItem::new(IDM_CMD_EXTRACT_TO, "Extract selected to…")
                        .glyph(0xE8B7)
                        .enabled(can_extract_arc)
                        .into(),
                    PopupMenuItem::new(IDM_CMD_EXTRACT_HERE, "Extract all here")
                        .glyph(0xE896)
                        .enabled(can_extract_arc)
                        .into(),
                    PopupMenuItem::new(
                        IDM_CMD_EXTRACT_SUBFOLDER,
                        format!("Extract all to \"{stem}\\\""),
                    )
                    .glyph(0xE8F4)
                    .enabled(can_extract_arc)
                    .into(),
                ];
                items.push(
                    PopupSubmenu::new("Extract", extract_children)
                        .glyph(0xE896)
                        .into(),
                );
                items.push(PopupMenuEntry::separator());
                items.push(
                    PopupMenuItem::new(IDM_CMD_COPY_NAMES, "Copy name(s)")
                        .glyph(0xE8C8)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_COPYPATH, "Copy as path\tCtrl+Shift+C")
                        .glyph(0xE71B)
                        .into(),
                );
            } else {
                let can_extract_arc =
                    !in_flight.blocks_selection(std::slice::from_ref(archive), false);
                let extract_children = vec![
                    PopupMenuItem::new(IDM_CMD_EXTRACT_HERE, "Extract all here")
                        .glyph(0xE896)
                        .tone(MenuTone::Accent)
                        .enabled(can_extract_arc)
                        .into(),
                    PopupMenuItem::new(
                        IDM_CMD_EXTRACT_SUBFOLDER,
                        format!("Extract all to \"{stem}\\\""),
                    )
                    .glyph(0xE8F4)
                    .enabled(can_extract_arc)
                    .into(),
                    PopupMenuItem::new(IDM_CMD_EXTRACT_TO, "Extract all to…")
                        .glyph(0xE8B7)
                        .enabled(can_extract_arc)
                        .into(),
                ];
                items.push(
                    PopupSubmenu::new("Extract", extract_children)
                        .glyph(0xE896)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_REFRESH, "Refresh\tF5")
                        .glyph(0xE72C)
                        .enabled(elig.can_refresh)
                        .into(),
                );
                items.push(PopupMenuEntry::separator());
                items.push(self.build_sort_submenu(false));
                items.push(self.build_view_submenu(false));
            }
            self.deferred_ui = Some(DeferredUiAction::PopupMenu {
                items,
                pt: screen_pt,
                kind: PopupKind::MoreOrList,
                pin_path: None,
            });
            return;
        }

        if matches!(self.active_tab().visible_location(), Location::RecycleBin) {
            if has_sel {
                let rb_sel = capture_recycle_selection(self.active_tab());
                let can_restore_sel =
                    !rb_sel.is_empty() && !in_flight.blocks_recycle_items(&rb_sel);
                items.push(
                    PopupMenuItem::new(IDM_CMD_RECYCLE_RESTORE, "Restore")
                        .glyph(0xE777)
                        .tone(MenuTone::Accent)
                        .default_action(true)
                        .enabled(can_restore_sel)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_RECYCLE_DELETE, "Delete permanently\tDel")
                        .glyph(0xE74D)
                        .tone(MenuTone::Danger)
                        .enabled(elig.can_delete)
                        .into(),
                );
                if elig.can_properties {
                    items.push(PopupMenuEntry::separator());
                    items.push(
                        PopupMenuItem::new(IDM_CMD_PROPS, "Properties\tAlt+Enter")
                            .glyph(0xE946)
                            .into(),
                    );
                }
            } else {
                let total_items = self
                    .active_tab()
                    .committed
                    .as_ref()
                    .map_or(0, |c| c.ordered_indices.len());
                let rb_all = capture_all_recycle_items(self.active_tab());
                items.push(
                    PopupMenuItem::new(IDM_CMD_RECYCLE_RESTORE_ALL, "Restore all items")
                        .glyph(0xE777)
                        .tone(MenuTone::Accent)
                        .enabled(total_items > 0 && !in_flight.blocks_recycle_items(&rb_all))
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_RECYCLE_EMPTY, "Empty Recycle Bin")
                        .glyph(0xE74D)
                        .tone(MenuTone::Danger)
                        .enabled(total_items > 0 && !in_flight.blocks_recycle_bin_empty())
                        .into(),
                );
                items.push(PopupMenuEntry::separator());
                items.push(
                    PopupMenuItem::new(IDM_CMD_REFRESH, "Refresh\tF5")
                        .glyph(0xE72C)
                        .enabled(elig.can_refresh)
                        .into(),
                );
                items.push(PopupMenuEntry::separator());
                items.push(self.build_sort_submenu(true));
                items.push(self.build_view_submenu(false));
                items.push(PopupMenuEntry::separator());
                items.push(
                    PopupMenuItem::new(IDM_CMD_SHOW_EXPLORER, "Open in File Explorer")
                        .glyph(0xEC50)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_RECYCLE_BIN_PROPS, "Properties")
                        .glyph(0xE946)
                        .into(),
                );
            }
            self.deferred_ui = Some(DeferredUiAction::PopupMenu {
                items,
                pt: screen_pt,
                kind: PopupKind::MoreOrList,
                pin_path: None,
            });
            return;
        }

        // Standard filesystem directory (`Location::FsPath`)
        if has_sel {
            let single_dir = sel_count == 1 && focused_is_dir;
            let single_file = sel_count == 1 && !focused_is_dir;
            if sel_count == 1 && elig.can_open {
                items.push(
                    PopupMenuItem::new(IDM_CMD_OPEN, "Open\tEnter")
                        .glyph(if focused_is_dir { 0xED25 } else { 0xE8E5 })
                        .tone(MenuTone::Accent)
                        .default_action(true)
                        .into(),
                );
            }
            if single_dir {
                items.push(
                    PopupMenuItem::new(IDM_CMD_OPEN_TAB, "Open folder in new tab")
                        .glyph(0xE710)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_OPEN_WIN, "Open folder in new window")
                        .glyph(0xE8A7)
                        .into(),
                );
                if let Some((true, ref fp)) = focused_target {
                    let focused_pinned = self.is_path_pinned(fp);
                    items.push(
                        if focused_pinned {
                            PopupMenuItem::new(IDM_CMD_PIN_FOCUSED, "Remove from Pinned")
                                .glyph(0xE77A)
                        } else {
                            PopupMenuItem::new(IDM_CMD_PIN_FOCUSED, "Pin to sidebar")
                                .glyph(0xE718)
                                .tone(MenuTone::Warm)
                        }
                        .into(),
                    );
                    if lf_avail && is_lightframe_folder_allowed(fp) {
                        items.push(
                            PopupMenuItem::new(IDM_CMD_LIGHTFRAME, "Open folder in LightFrame")
                                .app_icon(lf_icon, 0xEB9F)
                                .into(),
                        );
                    }
                    if has_clipboard_files() {
                        items.push(
                            PopupMenuItem::new(IDM_CMD_PASTE_INTO, "Paste into folder")
                                .glyph(0xE77F)
                                .enabled(!in_flight.blocks_new_item_in_dir(fp))
                                .into(),
                        );
                    }
                }
            } else if single_file {
                if let Some((false, ref fp)) = focused_target {
                    append_run_actions(&mut items, fp);
                    if is_archive_path(fp).is_some() {
                        items.push(
                            PopupMenuItem::new(IDM_CMD_OPEN_TAB, "Open archive in new tab")
                                .glyph(0xE710)
                                .into(),
                        );
                    }
                    // Whether it leads to a folder is only looked up when one of these is chosen:
                    // the menu must not wait for a target that may be offline.
                    if is_shortcut_file(fp) {
                        items.push(
                            PopupMenuItem::new(IDM_CMD_OPEN_TAB, "Open folder in new tab")
                                .glyph(0xE710)
                                .into(),
                        );
                        items.push(
                            PopupMenuItem::new(IDM_CMD_OPEN_WIN, "Open folder in new window")
                                .glyph(0xE8A7)
                                .into(),
                        );
                    }
                    if focused_is_image && lf_avail {
                        items.push(
                            PopupMenuItem::new(IDM_CMD_LIGHTFRAME, "Open in LightFrame")
                                .app_icon(lf_icon, 0xEB9F)
                                .into(),
                        );
                    }
                    if lp_avail && is_lightpad_candidate_path(fp) {
                        items.push(
                            PopupMenuItem::new(IDM_CMD_LIGHTPAD, "Open in LightPad")
                                .app_icon(lp_icon, 0xE70F)
                                .into(),
                        );
                    }
                }
                if has_fs {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_OPEN_WITH, "Open with…")
                            .glyph(0xE7AC)
                            .into(),
                    );
                }
            }
            if has_fs && sel_count == 1 {
                items.push(
                    PopupMenuItem::new(IDM_CMD_QUICKLOOK, "Quick Look\tSpace")
                        .glyph(0xE890)
                        .into(),
                );
            }
            if has_fs
                && single_file
                && let Some((false, ref fp)) = focused_target
                && is_archive_path(fp).is_some()
            {
                let stem = archive_stem(fp);
                let can_extract_fp = !in_flight.blocks_selection(std::slice::from_ref(fp), false);
                let extract_children = vec![
                    PopupMenuItem::new(IDM_CMD_EXTRACT_HERE, "Extract here")
                        .glyph(0xE896)
                        .enabled(can_extract_fp)
                        .into(),
                    PopupMenuItem::new(
                        IDM_CMD_EXTRACT_SUBFOLDER,
                        format!("Extract to \"{stem}\\\""),
                    )
                    .glyph(0xE8F4)
                    .enabled(can_extract_fp)
                    .into(),
                    PopupMenuItem::new(IDM_CMD_EXTRACT_TO, "Extract to…")
                        .glyph(0xE8B7)
                        .enabled(can_extract_fp)
                        .into(),
                ];
                items.push(PopupMenuEntry::separator());
                items.push(
                    PopupSubmenu::new("Extract", extract_children)
                        .glyph(0xE896)
                        .into(),
                );
            }
            if has_fs && sel_count > 0 {
                let can_compress =
                    capture_conflict_free_selection(self.active_tab(), &in_flight, false)
                        .is_some_and(|cap| !in_flight.blocks_new_item_in_dir(&cap.committed_dir));
                let compress_children = vec![
                    PopupMenuItem::new(IDM_CMD_COMPRESS_ZIP, "Compress to ZIP")
                        .glyph(0xE7B8)
                        .enabled(can_compress)
                        .into(),
                    PopupMenuItem::new(IDM_CMD_COMPRESS_7Z, "Compress to 7z")
                        .glyph(0xE7B8)
                        .enabled(can_compress)
                        .into(),
                ];
                items.push(
                    PopupSubmenu::new("Compress", compress_children)
                        .glyph(0xE7B8)
                        .into(),
                );
            }
            if has_fs {
                let can_duplicate =
                    capture_conflict_free_selection(self.active_tab(), &in_flight, false)
                        .is_some_and(|cap| !in_flight.blocks_new_item_in_dir(&cap.committed_dir));
                let can_multi_rename =
                    capture_conflict_free_selection(self.active_tab(), &in_flight, true)
                        .is_some_and(|cap| cap.sources.len() > 1);
                items.push(PopupMenuEntry::separator());
                items.push(
                    PopupMenuItem::new(IDM_CMD_CUT, "Cut\tCtrl+X")
                        .glyph(0xE8C6)
                        .enabled(elig.can_cut)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_COPY, "Copy\tCtrl+C")
                        .glyph(0xE8C8)
                        .enabled(elig.can_copy)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_QUICK_DUPLICATE, "Duplicate\tCtrl+D")
                        .glyph(0xE8C8)
                        .enabled(can_duplicate)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_MOVE_TO, "Move to…\tCtrl+Shift+M")
                        .glyph(0xE8DE)
                        .enabled(elig.can_move_to)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_COPY_TO, "Copy to…")
                        .glyph(0xE8C8)
                        .enabled(elig.can_copy_to)
                        .into(),
                );
                if sel_count == 1 {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_CREATE_SHORTCUT, "Create shortcut")
                            .glyph(0xE71B)
                            .into(),
                    );
                }
                if sel_count > 1 {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_MULTI_RENAME, "Multi-Rename…\tF2")
                            .glyph(0xE8AC)
                            .enabled(can_multi_rename)
                            .into(),
                    );
                } else {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_RENAME, "Rename\tF2")
                            .glyph(0xE8AC)
                            .enabled(elig.can_rename)
                            .into(),
                    );
                }
                items.push(
                    PopupMenuItem::new(IDM_CMD_DELETE, "Delete\tDel")
                        .glyph(0xE74D)
                        .tone(MenuTone::Danger)
                        .enabled(elig.can_delete)
                        .into(),
                );
            }
            items.push(PopupMenuEntry::separator());
            if elig.can_copy_as_path {
                items.push(
                    PopupMenuItem::new(IDM_CMD_COPYPATH, "Copy as path\tCtrl+Shift+C")
                        .glyph(0xE71B)
                        .into(),
                );
            }
            items.push(
                PopupMenuItem::new(IDM_CMD_COPY_NAMES, "Copy name(s)")
                    .glyph(0xE8C8)
                    .into(),
            );
            if has_fs {
                items.push(
                    PopupMenuItem::new(IDM_CMD_COPY_REL_PATH, "Copy relative path")
                        .glyph(0xE8C8)
                        .into(),
                );
                if sel_count == 1 {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_OPEN_TERMINAL, "Open terminal here")
                            .glyph(0xE756)
                            .into(),
                    );
                }
                if sel_count == 1 && self.active_tab().is_showing_search_results() {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_OPEN_FILE_LOCATION, "Open file location")
                            .glyph(0xED25)
                            .into(),
                    );
                }
                if sel_count == 1 {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_SHOW_EXPLORER, "Show in File Explorer")
                            .glyph(0xEC50)
                            .into(),
                    );
                }
                items.push(
                    PopupMenuItem::new(IDM_CMD_SHELL_MORE, "More options…")
                        .glyph(0xE712)
                        .into(),
                );
            }
            if elig.can_properties {
                items.push(PopupMenuEntry::separator());
                items.push(
                    PopupMenuItem::new(IDM_CMD_PROPS, "Properties\tAlt+Enter")
                        .glyph(0xE946)
                        .into(),
                );
            }
        } else {
            // Background context menu in `Location::FsPath`
            if has_fs {
                items.push(
                    PopupMenuItem::new(IDM_CMD_PASTE, "Paste\tCtrl+V")
                        .glyph(0xE77F)
                        .enabled(elig.can_paste)
                        .into(),
                );
                if has_clipboard_files() {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_PASTE_SHORTCUT, "Paste shortcut")
                            .glyph(0xE71B)
                            .into(),
                    );
                }
                if let Some(undo_lbl) = self.undo_stack.peek_undo_label() {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_UNDO, format!("Undo {undo_lbl}\tCtrl+Z"))
                            .glyph(0xE7A7)
                            .into(),
                    );
                }
                if let Some(redo_lbl) = self.undo_stack.peek_redo_label() {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_REDO, format!("Redo {redo_lbl}\tCtrl+Y"))
                            .glyph(0xE7A6)
                            .into(),
                    );
                }
                let new_children = vec![
                    PopupMenuItem::new(IDM_CMD_NEWFOLDER, "Folder\tCtrl+Shift+N")
                        .glyph(0xE8F4)
                        .tone(MenuTone::Accent)
                        .enabled(elig.can_new_folder)
                        .into(),
                    PopupMenuItem::new(IDM_CMD_NEW_TEXT_FILE, "Text file (.txt)")
                        .glyph(0xE8A5)
                        .enabled(elig.can_new_folder)
                        .into(),
                ];
                items.push(PopupSubmenu::new("New", new_children).glyph(0xE710).into());
            }
            items.push(
                PopupMenuItem::new(IDM_CMD_REFRESH, "Refresh\tF5")
                    .glyph(0xE72C)
                    .enabled(elig.can_refresh)
                    .into(),
            );
            items.push(PopupMenuEntry::separator());
            items.push(self.build_sort_submenu(false));
            items.push(self.build_view_submenu(true));
            if has_fs {
                let ev_avail = self.is_everything_available();
                let ev_icon = if ev_avail {
                    self.everything_icon()
                } else {
                    None
                };
                let cur_dir = self.active_tab().visible_location().as_fs_path().cloned();
                items.push(PopupMenuEntry::separator());
                let cur_pinned = cur_dir.as_ref().is_some_and(|p| self.is_path_pinned(p));
                items.push(
                    if cur_pinned {
                        PopupMenuItem::new(IDM_CMD_PIN, "Unpin current folder").glyph(0xE77A)
                    } else {
                        PopupMenuItem::new(IDM_CMD_PIN, "Pin current folder")
                            .glyph(0xE718)
                            .tone(MenuTone::Warm)
                    }
                    .into(),
                );
                if lf_avail && cur_dir.as_ref().is_some_and(is_lightframe_folder_allowed) {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_LIGHTFRAME, "Open folder in LightFrame")
                            .app_icon(lf_icon, 0xEB9F)
                            .into(),
                    );
                }
                if ev_avail {
                    items.push(
                        PopupMenuItem::new(
                            IDM_CMD_EVERYTHING,
                            "Open folder in Everything\tCtrl+Shift+F",
                        )
                        .app_icon(ev_icon, 0xE721)
                        .into(),
                    );
                }
                items.push(
                    PopupMenuItem::new(IDM_CMD_COPYPATH, "Copy folder path")
                        .glyph(0xE71B)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_OPEN_TERMINAL, "Open terminal here")
                        .glyph(0xE756)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_SHOW_EXPLORER, "Show in File Explorer")
                        .glyph(0xEC50)
                        .into(),
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_SHELL_MORE, "More options…")
                        .glyph(0xE712)
                        .into(),
                );
                items.push(PopupMenuEntry::separator());
                items.push(
                    PopupMenuItem::new(IDM_CMD_PROPS, "Properties\tAlt+Enter")
                        .glyph(0xE946)
                        .into(),
                );
            }
        }
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt: screen_pt,
            kind: PopupKind::MoreOrList,
            pin_path: None,
        });
    }

    pub(super) fn prepare_tree_context_menu(&mut self, screen_pt: POINT) {
        let mut client_pt = screen_pt;
        unsafe {
            let _ = ScreenToClient(self.treeview.hwnd, &mut client_pt);
        }
        let mut ht = TVHITTESTINFO {
            pt: client_pt,
            ..Default::default()
        };
        let hitem = unsafe {
            SendMessageW(
                self.treeview.hwnd,
                TVM_HITTEST,
                None,
                Some(LPARAM(&mut ht as *mut _ as isize)),
            )
            .0
        };
        self.prepare_tree_context_menu_for_hitem(hitem, screen_pt);
    }

    pub(super) fn prepare_tree_context_menu_for_hitem(&mut self, hitem: isize, screen_pt: POINT) {
        let Some(meta) = self.treeview.node_by_hitem(hitem).cloned() else {
            return;
        };
        let lf_avail = self.is_companion_available(CompanionApp::LightFrame);
        let lf_icon = if lf_avail {
            self.companion_icon(CompanionApp::LightFrame)
        } else {
            None
        };
        let ev_avail = self.is_everything_available();
        let ev_icon = if ev_avail {
            self.everything_icon()
        } else {
            None
        };
        match meta.kind {
            TreeNodeKind::Pin { index, path } => {
                let mut items = vec![
                    PopupMenuItem::new(IDM_PIN_OPEN, "Open")
                        .glyph(0xED25)
                        .tone(MenuTone::Accent)
                        .default_action(true)
                        .into(),
                    PopupMenuItem::new(IDM_PIN_OPEN_TAB, "Open in new tab")
                        .glyph(0xE710)
                        .into(),
                    PopupMenuItem::new(IDM_TREE_OPEN_WIN, "Open in new window")
                        .glyph(0xE8A7)
                        .into(),
                    PopupMenuEntry::separator(),
                ];
                append_tree_folder_actions(
                    &mut items,
                    lf_avail && is_lightframe_folder_allowed(&path),
                    lf_icon,
                    ev_avail,
                    ev_icon,
                );
                let pin_count = self.settings.pins.len();
                items.extend([
                    PopupMenuEntry::separator(),
                    PopupMenuItem::new(IDM_PIN_MOVE_UP, "Move up")
                        .glyph(0xE74A)
                        .enabled(index > 0)
                        .into(),
                    PopupMenuItem::new(IDM_PIN_MOVE_DOWN, "Move down")
                        .glyph(0xE74B)
                        .enabled(index + 1 < pin_count)
                        .into(),
                    PopupMenuItem::new(IDM_PIN_REMOVE, "Remove from Pinned")
                        .glyph(0xE77A)
                        .tone(MenuTone::Danger)
                        .into(),
                ]);
                self.deferred_ui = Some(DeferredUiAction::PopupMenu {
                    items,
                    pt: screen_pt,
                    kind: PopupKind::TreePin(index),
                    pin_path: Some(path),
                });
            }
            TreeNodeKind::Drive { path } | TreeNodeKind::Folder { path } => {
                let s = path.to_string_lossy();
                let is_pinned = self
                    .settings
                    .pins
                    .iter()
                    .any(|p| p.path.eq_ignore_ascii_case(&s));
                let is_drive = is_drive_root(&path);
                let drive_info = if is_drive {
                    self.drives
                        .iter()
                        .find(|drive| same_drive_letter(&path, &drive.root))
                } else {
                    None
                };
                let mut items = vec![
                    PopupMenuItem::new(IDM_TREE_OPEN, "Open")
                        .glyph(if is_drive { 0xEDA2 } else { 0xED25 })
                        .tone(MenuTone::Accent)
                        .default_action(true)
                        .into(),
                    PopupMenuItem::new(IDM_TREE_OPEN_TAB, "Open in new tab")
                        .glyph(0xE710)
                        .into(),
                    PopupMenuItem::new(IDM_TREE_OPEN_WIN, "Open in new window")
                        .glyph(0xE8A7)
                        .into(),
                    PopupMenuEntry::separator(),
                    if is_pinned {
                        PopupMenuItem::new(IDM_TREE_PIN_TOGGLE, "Remove from Pinned").glyph(0xE77A)
                    } else {
                        PopupMenuItem::new(IDM_TREE_PIN_TOGGLE, "Pin to sidebar")
                            .glyph(0xE718)
                            .tone(MenuTone::Warm)
                    }
                    .into(),
                ];
                if drive_info.is_some_and(eject_allowed) {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_EJECT, "Eject")
                            .glyph(0xE8FB)
                            .into(),
                    );
                }
                if drive_info.is_some_and(|d| d.drive_type == DRIVE_REMOTE) {
                    items.push(
                        PopupMenuItem::new(IDM_CMD_DISCONNECT_DRIVE, "Disconnect network drive")
                            .glyph(0xE8CD)
                            .tone(MenuTone::Danger)
                            .into(),
                    );
                }
                items.push(PopupMenuEntry::separator());
                append_tree_folder_actions(
                    &mut items,
                    lf_avail && is_lightframe_folder_allowed(&path),
                    lf_icon,
                    ev_avail,
                    ev_icon,
                );
                items.push(
                    PopupMenuItem::new(IDM_CMD_SHELL_MORE, "More options…")
                        .glyph(0xE712)
                        .into(),
                );
                self.deferred_ui = Some(DeferredUiAction::PopupMenu {
                    items,
                    pt: screen_pt,
                    kind: PopupKind::TreeNode(Location::FsPath(path.clone())),
                    pin_path: Some(path),
                });
            }
            TreeNodeKind::ThisPc => {
                let items = vec![
                    PopupMenuItem::new(IDM_TREE_OPEN, "Open")
                        .glyph(0xE7F8)
                        .tone(MenuTone::Accent)
                        .default_action(true)
                        .into(),
                    PopupMenuItem::new(IDM_TREE_OPEN_TAB, "Open in new tab")
                        .glyph(0xE710)
                        .into(),
                ];
                self.deferred_ui = Some(DeferredUiAction::PopupMenu {
                    items,
                    pt: screen_pt,
                    kind: PopupKind::TreeNode(Location::ThisPc),
                    pin_path: None,
                });
            }
            TreeNodeKind::RecycleBin => {
                let known_empty = self.tabs.iter().any(|t| {
                    t.committed.as_ref().is_some_and(|v| {
                        matches!(v.location, Location::RecycleBin)
                            && !v.is_streaming
                            && v.snapshot.entries.is_empty()
                    })
                });
                let items = vec![
                    PopupMenuItem::new(IDM_TREE_OPEN, "Open")
                        .glyph(0xE74D)
                        .tone(MenuTone::Accent)
                        .default_action(true)
                        .into(),
                    PopupMenuItem::new(IDM_TREE_OPEN_TAB, "Open in new tab")
                        .glyph(0xE710)
                        .into(),
                    PopupMenuItem::new(IDM_TREE_OPEN_WIN, "Open in new window")
                        .glyph(0xE8A7)
                        .into(),
                    PopupMenuEntry::separator(),
                    PopupMenuItem::new(IDM_TREE_EMPTY_RECYCLE, "Empty Recycle Bin")
                        .glyph(0xE74D)
                        .tone(MenuTone::Danger)
                        .enabled(!known_empty && !self.in_flight_ops().blocks_recycle_bin_empty())
                        .into(),
                    PopupMenuItem::new(IDM_TREE_SHOW_EXPLORER, "Open in File Explorer")
                        .glyph(0xEC50)
                        .into(),
                    PopupMenuItem::new(IDM_CMD_RECYCLE_BIN_PROPS, "Properties")
                        .glyph(0xE946)
                        .into(),
                ];
                self.deferred_ui = Some(DeferredUiAction::PopupMenu {
                    items,
                    pt: screen_pt,
                    kind: PopupKind::TreeNode(Location::RecycleBin),
                    pin_path: None,
                });
            }
            TreeNodeKind::PinnedHeader | TreeNodeKind::More { .. } => {}
        }
    }

    pub(super) fn prepare_header_context_menu(&mut self, screen_pt: POINT) {
        let clicked_col = self.listview.hit_test_header_column(screen_pt);
        let enabled_cols = self.settings.effective_details_columns();
        let mut quick_cols: Vec<String> = Vec::new();
        let mut push_unique = |canon: &str| {
            if !canon.eq_ignore_ascii_case(COL_NAME)
                && !canon.eq_ignore_ascii_case(COL_FOLDER)
                && !quick_cols.iter().any(|c| c.eq_ignore_ascii_case(canon))
                && quick_cols.len() < 32
            {
                quick_cols.push(canon.to_string());
            }
        };
        for base in [COL_DATE_MODIFIED, COL_TYPE, COL_SIZE, COL_DATE_CREATED] {
            push_unique(base);
        }
        for active in &enabled_cols {
            push_unique(active);
        }
        for suggested in [
            "System.Author",
            "System.Keywords",
            "System.Title",
            COL_DATE_ACCESSED,
            COL_ATTRIBUTES,
            COL_EXTENSION,
        ] {
            push_unique(suggested);
        }

        let mut items: Vec<PopupMenuEntry> = vec![
            PopupMenuItem::new(IDM_COL_SIZE_ONE, "Size Column to Fit")
                .enabled(clicked_col.is_some())
                .into(),
            PopupMenuItem::new(IDM_COL_SIZE_ALL, "Size All Columns to Fit").into(),
            PopupMenuEntry::separator(),
            PopupMenuItem::new(0, "Name")
                .checked(true)
                .enabled(false)
                .into(),
        ];
        for (idx, canon) in quick_cols.iter().enumerate() {
            let desc = resolve_descriptor_by_canonical(canon, &self.column_catalog);
            let is_checked = enabled_cols.iter().any(|c| c.eq_ignore_ascii_case(canon));
            items.push(
                PopupMenuItem::new(IDM_COL_TOGGLE_BASE + idx as u32, desc.display_name)
                    .checked(is_checked)
                    .into(),
            );
        }
        items.push(PopupMenuEntry::separator());
        items.push(PopupMenuItem::new(IDM_COL_MORE, "More...").into());
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt: screen_pt,
            kind: PopupKind::ColumnHeader {
                clicked_col,
                quick_cols,
            },
            pin_path: None,
        });
    }

    pub(super) fn prepare_tab_context_menu(&mut self, tab_idx: usize, screen_pt: POINT) {
        if tab_idx >= self.tabs.len() {
            return;
        }
        let tab_count = self.tabs.len();
        let has_right = tab_idx + 1 < tab_count;
        let has_others = tab_count > 1;
        let has_closed = !self.closed_tabs.is_empty();
        let mut items = vec![
            PopupMenuItem::new(IDM_TAB_DUPLICATE, "Duplicate tab\tCtrl+Shift+D")
                .glyph(0xE8C8)
                .into(),
            PopupMenuItem::new(IDM_TAB_COPY_PATH, "Copy path")
                .glyph(0xE71B)
                .into(),
            PopupMenuEntry::separator(),
            PopupMenuItem::new(IDM_TAB_CLOSE, "Close tab\tCtrl+W")
                .glyph(0xE711)
                .into(),
        ];
        if has_others {
            items.push(PopupMenuItem::new(IDM_TAB_CLOSE_OTHERS, "Close other tabs").into());
        }
        if has_right {
            items.push(PopupMenuItem::new(IDM_TAB_CLOSE_RIGHT, "Close tabs to the right").into());
        }
        if has_closed {
            items.push(PopupMenuEntry::separator());
            items.push(
                PopupMenuItem::new(IDM_TAB_REOPEN, "Reopen closed tab\tCtrl+Shift+T")
                    .glyph(0xE7A7)
                    .into(),
            );
        }
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt: screen_pt,
            kind: PopupKind::TabContext(tab_idx),
            pin_path: None,
        });
    }

    pub(super) fn prepare_breadcrumb_context_menu(&mut self, loc: Location, screen_pt: POINT) {
        let is_fs = loc.as_fs_path().is_some();
        let mut items = vec![
            PopupMenuItem::new(IDM_BREAD_OPEN_TAB, "Open in new tab")
                .glyph(0xE710)
                .into(),
            PopupMenuItem::new(IDM_BREAD_COPY_PATH, "Copy path")
                .glyph(0xE71B)
                .into(),
        ];
        if is_fs {
            items.push(
                PopupMenuItem::new(IDM_BREAD_OPEN_TERMINAL, "Open terminal here")
                    .glyph(0xE756)
                    .into(),
            );
        }
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt: screen_pt,
            kind: PopupKind::BreadcrumbContext(loc),
            pin_path: None,
        });
    }

    pub(super) fn prepare_breadcrumb_children_menu(&mut self, loc: Location, sep_rect: RECT) {
        if let Some(prev) = self.breadcrumb_cancel.take() {
            prev.store(true, Ordering::Release);
        }
        self.breadcrumb_req_gen = self.breadcrumb_req_gen.wrapping_add(1);
        match loc {
            Location::ThisPc => {
                let children: Vec<(String, Location)> = self
                    .drives
                    .iter()
                    .map(|dr| (dr.list_name(), Location::FsPath(dr.root.clone())))
                    .collect();
                self.show_breadcrumb_children_popup(children, None, false, sep_rect);
            }
            Location::FsPath(dir) => {
                let cancel = Arc::new(AtomicBool::new(false));
                self.breadcrumb_cancel = Some(Arc::clone(&cancel));
                self.jobs.spawn_breadcrumb_children(
                    self.breadcrumb_req_gen,
                    dir,
                    sep_rect,
                    self.settings.show_hidden,
                    self.settings.show_protected_system,
                    cancel,
                );
            }
            _ => {}
        }
    }

    pub(super) fn show_breadcrumb_children_popup(
        &mut self,
        children_locs: Vec<(String, Location)>,
        parent_dir: Option<WidePath>,
        has_more: bool,
        sep_rect: RECT,
    ) {
        if children_locs.is_empty() {
            return;
        }
        let mut items = Vec::with_capacity(children_locs.len() + usize::from(has_more) * 2);
        let mut locs = Vec::with_capacity(children_locs.len() + usize::from(has_more));
        for (idx, (label, child_loc)) in children_locs.into_iter().enumerate() {
            items.push(
                PopupMenuItem::new(IDM_BASE_BREAD_CHILD + idx as u32, label)
                    .glyph(0xED25)
                    .into(),
            );
            locs.push(child_loc);
        }
        if has_more && let Some(dir) = parent_dir {
            let idx = locs.len();
            items.push(PopupMenuEntry::separator());
            items.push(
                PopupMenuItem::new(
                    IDM_BASE_BREAD_CHILD + idx as u32,
                    format!("Open \"{}\" to view all…", dir.display_name()),
                )
                .glyph(0xE8B7)
                .into(),
            );
            locs.push(Location::FsPath(dir));
        }
        let pt = client_pt_to_screen(self.hwnd, sep_rect.left, sep_rect.bottom);
        self.deferred_ui = Some(DeferredUiAction::PopupMenu {
            items,
            pt,
            kind: PopupKind::BreadcrumbChildren(locs),
            pin_path: None,
        });
    }

    pub(super) fn dispatch_popup_command(
        &mut self,
        kind: PopupKind,
        cmd: u32,
        pin_path: Option<WidePath>,
    ) {
        if cmd == 0 {
            return;
        }
        match kind {
            PopupKind::Elided => {
                if cmd >= IDM_BASE_ELIDED {
                    let idx = (cmd - IDM_BASE_ELIDED) as usize;
                    if let Some((_, loc)) = self.chrome.elided_locations.get(idx).cloned() {
                        self.start_navigation(self.active_tab, loc, None, None);
                    }
                }
            }
            PopupKind::TabOverflow => {
                if cmd >= IDM_BASE_TAB {
                    let idx = (cmd - IDM_BASE_TAB) as usize;
                    self.switch_to_tab(idx);
                }
            }
            PopupKind::Sort => match cmd {
                IDM_SORT_NAME => self.execute_command(Command::SortBy(SortColumn::Name)),
                IDM_SORT_DATE => self.execute_command(Command::SortBy(SortColumn::DateModified)),
                IDM_SORT_TYPE => self.execute_command(Command::SortBy(SortColumn::Type)),
                IDM_SORT_SIZE => self.execute_command(Command::SortBy(SortColumn::Size)),
                IDM_SORT_CREATED => self.execute_command(Command::SortBy(SortColumn::DateCreated)),
                IDM_SORT_ACCESSED => {
                    self.execute_command(Command::SortBy(SortColumn::DateAccessed))
                }
                IDM_SORT_ATTRS => self.execute_command(Command::SortBy(SortColumn::Attributes)),
                IDM_SORT_EXT => self.execute_command(Command::SortBy(SortColumn::Extension)),
                IDM_SORT_FOLDER => self.execute_command(Command::SortBy(SortColumn::Folder)),
                IDM_SORT_ASC => self.set_sort_direction(SortDirection::Ascending),
                IDM_SORT_DESC => self.set_sort_direction(SortDirection::Descending),
                IDM_SORT_REMEMBER => self.execute_command(Command::RememberFolderSort),
                IDM_SORT_RESET => self.execute_command(Command::ResetFolderSort),
                _ => {}
            },
            PopupKind::View => match cmd {
                IDM_VIEW_NAVPANE => self.execute_command(Command::ToggleNavPane),
                IDM_VIEW_SYNC_TREE => self.execute_command(Command::SyncTreeToFolder),
                IDM_VIEW_HIDDEN => self.execute_command(Command::ToggleHidden),
                IDM_VIEW_PROTECTED_OS => self.execute_command(Command::ToggleProtectedSystem),
                IDM_VIEW_COMPACT => self.execute_command(Command::ToggleCompactRows),
                IDM_VIEW_DETAILS => {
                    self.execute_command(Command::SetFolderView(FolderViewMode::Detailed))
                }
                IDM_VIEW_LIST => self.execute_command(Command::SetFolderView(FolderViewMode::List)),
                IDM_VIEW_SMALL => {
                    self.execute_command(Command::SetFolderView(FolderViewMode::SmallIcons))
                }
                IDM_VIEW_THUMBS => {
                    self.execute_command(Command::SetFolderView(FolderViewMode::Thumbnails))
                }
                IDM_SORT_REMEMBER => self.execute_command(Command::RememberFolderSort),
                IDM_SORT_RESET => self.execute_command(Command::ResetFolderSort),
                _ => {}
            },
            PopupKind::Filter => match cmd {
                IDM_FILTER_SUBFOLDERS => self.execute_command(Command::ToggleSearchSubfolders),
                IDM_FILTER_REGEX => self.execute_command(Command::ToggleSearchRegex),
                IDM_FILTER_EVERYTHING_IDX => self.execute_command(Command::ToggleSearchEverything),
                IDM_CMD_EVERYTHING => self.execute_command(Command::OpenInEverything),
                IDM_CMD_CLEAR_FILTER => self.execute_command(Command::ClearFilter),
                _ => {}
            },
            PopupKind::MoreOrList => {
                self.dispatch_menu_id(cmd);
            }
            PopupKind::EverythingConfig => match cmd {
                IDM_CMD_EV_AUTO => {
                    self.settings.everything_mode = EverythingMode::Auto;
                    self.settings.everything_custom_path.clear();
                    self.dirty_settings.everything = true;
                    self.everything_available = None;
                    self.companion_icons.invalidate(AppIconSlot::Everything);
                }
                IDM_CMD_EV_DISABLE => {
                    self.settings.everything_mode = EverythingMode::Disabled;
                    self.dirty_settings.everything = true;
                    self.everything_available = Some(false);
                    self.companion_icons.invalidate(AppIconSlot::Everything);
                }
                IDM_CMD_EV_CHOOSE => {
                    self.deferred_ui = Some(DeferredUiAction::PickEverythingExe);
                }
                _ => {}
            },
            PopupKind::LightPadConfig => match cmd {
                IDM_CMD_LP_AUTO => {
                    self.settings.lightpad_mode = EverythingMode::Auto;
                    self.settings.lightpad_custom_path.clear();
                    self.dirty_settings.companions = true;
                    self.lightpad_available = None;
                    self.companion_icons.invalidate(AppIconSlot::LightPad);
                }
                IDM_CMD_LP_DISABLE => {
                    self.settings.lightpad_mode = EverythingMode::Disabled;
                    self.dirty_settings.companions = true;
                    self.lightpad_available = Some(false);
                    self.companion_icons.invalidate(AppIconSlot::LightPad);
                }
                IDM_CMD_LP_CHOOSE => {
                    self.deferred_ui =
                        Some(DeferredUiAction::PickCompanionExe(CompanionApp::LightPad));
                }
                _ => {}
            },
            PopupKind::LightFrameConfig => match cmd {
                IDM_CMD_LF_AUTO => {
                    self.settings.lightframe_mode = EverythingMode::Auto;
                    self.settings.lightframe_custom_path.clear();
                    self.dirty_settings.companions = true;
                    self.lightframe_available = None;
                    self.companion_icons.invalidate(AppIconSlot::LightFrame);
                }
                IDM_CMD_LF_DISABLE => {
                    self.settings.lightframe_mode = EverythingMode::Disabled;
                    self.dirty_settings.companions = true;
                    self.lightframe_available = Some(false);
                    self.companion_icons.invalidate(AppIconSlot::LightFrame);
                }
                IDM_CMD_LF_CHOOSE => {
                    self.deferred_ui =
                        Some(DeferredUiAction::PickCompanionExe(CompanionApp::LightFrame));
                }
                _ => {}
            },
            PopupKind::TreePin(index) => match cmd {
                IDM_PIN_OPEN => {
                    if let Some(p) = pin_path {
                        self.start_navigation(self.active_tab, Location::FsPath(p), None, None);
                    }
                }
                IDM_PIN_OPEN_TAB => {
                    if let Some(p) = pin_path {
                        self.open_tab(Location::FsPath(p), false);
                    }
                }
                IDM_TREE_OPEN_WIN => {
                    if let Some(p) = pin_path {
                        launch_new_window_at(&Location::FsPath(p));
                    }
                }
                IDM_TREE_LIGHTFRAME => {
                    if let Some(p) = pin_path {
                        let _ = launch_companion(
                            CompanionApp::LightFrame,
                            self.settings.lightframe_mode,
                            &self.settings.lightframe_custom_path,
                            &[p],
                        );
                    }
                }
                IDM_TREE_EVERYTHING => {
                    if let Some(p) = pin_path {
                        self.launch_everything_dir(&p);
                    }
                }
                IDM_TREE_OPEN_TERMINAL => {
                    if let Some(p) = pin_path {
                        self.deferred_ui = Some(DeferredUiAction::OpenTerminalHere(p));
                    }
                }
                IDM_TREE_COPY_PATH => {
                    if let Some(p) = pin_path {
                        let text = format!("\"{}\"", p.to_string_lossy());
                        copy_unicode_text_to_clipboard(self.hwnd, &text);
                    }
                }
                IDM_TREE_SHOW_EXPLORER => {
                    if let Some(p) = pin_path {
                        self.deferred_ui = Some(DeferredUiAction::ShowInExplorer {
                            path: p,
                            select_item: false,
                        });
                    }
                }
                IDM_TREE_PROPS => {
                    if let Some(p) = pin_path {
                        self.deferred_ui = Some(DeferredUiAction::ShowProperties(p));
                    }
                }
                IDM_PIN_MOVE_UP => self.move_pin(index, -1),
                IDM_PIN_MOVE_DOWN => self.move_pin(index, 1),
                IDM_PIN_REMOVE => self.remove_pin_at(index),
                _ => {}
            },
            PopupKind::TreeNode(loc) => match cmd {
                IDM_TREE_OPEN => {
                    self.start_navigation(self.active_tab, loc, None, None);
                }
                IDM_TREE_OPEN_TAB => {
                    self.open_tab(loc, false);
                }
                IDM_TREE_OPEN_WIN => {
                    launch_new_window_at(&loc);
                }
                IDM_TREE_PIN_TOGGLE => {
                    if let Some(p) = pin_path {
                        self.toggle_pin_path(&p);
                    }
                }
                IDM_TREE_LIGHTFRAME => {
                    if let Some(p) = pin_path {
                        let _ = launch_companion(
                            CompanionApp::LightFrame,
                            self.settings.lightframe_mode,
                            &self.settings.lightframe_custom_path,
                            &[p],
                        );
                    }
                }
                IDM_TREE_EVERYTHING => {
                    if let Some(p) = pin_path {
                        self.launch_everything_dir(&p);
                    }
                }
                IDM_TREE_OPEN_TERMINAL => {
                    if let Some(p) = pin_path {
                        self.deferred_ui = Some(DeferredUiAction::OpenTerminalHere(p));
                    }
                }
                IDM_TREE_COPY_PATH => {
                    if let Some(p) = pin_path {
                        let text = format!("\"{}\"", p.to_string_lossy());
                        copy_unicode_text_to_clipboard(self.hwnd, &text);
                    }
                }
                IDM_TREE_SHOW_EXPLORER => {
                    if let Some(p) = pin_path {
                        self.deferred_ui = Some(DeferredUiAction::ShowInExplorer {
                            path: p,
                            select_item: false,
                        });
                    } else if matches!(loc, Location::RecycleBin) {
                        self.deferred_ui = Some(DeferredUiAction::OpenRecycleBinInExplorer);
                    }
                }
                IDM_TREE_EMPTY_RECYCLE => {
                    self.execute_command(Command::EmptyRecycleBin);
                }
                IDM_TREE_PROPS => {
                    if let Some(p) = pin_path {
                        if is_drive_root(&p) {
                            self.deferred_ui = Some(DeferredUiAction::ShowDriveProperties(p));
                        } else {
                            self.deferred_ui = Some(DeferredUiAction::ShowProperties(p));
                        }
                    }
                }
                IDM_CMD_RECYCLE_BIN_PROPS => {
                    self.deferred_ui = Some(DeferredUiAction::ShowRecycleBinProperties);
                }
                IDM_CMD_EJECT => {
                    if let Some(p) = pin_path {
                        self.queue_eject(p);
                    }
                }
                IDM_CMD_DISCONNECT_DRIVE => {
                    if let Some(p) = pin_path {
                        self.deferred_ui = Some(DeferredUiAction::DisconnectDrive(p));
                    }
                }
                IDM_CMD_SHELL_MORE => {
                    if let Some(p) = pin_path {
                        let mut pt = POINT::default();
                        unsafe {
                            let _ = GetCursorPos(&mut pt);
                        }
                        self.deferred_ui =
                            Some(DeferredUiAction::OpenShellMoreOptions { paths: vec![p], pt });
                    }
                }
                _ => {}
            },
            PopupKind::TabContext(tab_idx) => match cmd {
                IDM_TAB_DUPLICATE => {
                    if tab_idx < self.tabs.len() {
                        self.switch_to_tab(tab_idx);
                        self.duplicate_active_tab();
                    }
                }
                IDM_TAB_CLOSE => self.close_tab(tab_idx),
                IDM_TAB_CLOSE_OTHERS => self.close_other_tabs(tab_idx),
                IDM_TAB_CLOSE_RIGHT => self.close_tabs_to_right(tab_idx),
                IDM_TAB_REOPEN => self.reopen_closed_tab(),
                IDM_TAB_COPY_PATH => {
                    if let Some(t) = self.tabs.get(tab_idx) {
                        let text = format!("\"{}\"", t.visible_location().edit_string());
                        copy_unicode_text_to_clipboard(self.hwnd, &text);
                    }
                }
                _ => {}
            },
            PopupKind::BreadcrumbContext(loc) => match cmd {
                IDM_BREAD_OPEN_TAB => self.open_tab(loc, false),
                IDM_BREAD_COPY_PATH => {
                    let text = format!("\"{}\"", loc.edit_string());
                    copy_unicode_text_to_clipboard(self.hwnd, &text);
                }
                IDM_BREAD_OPEN_TERMINAL => {
                    if let Location::FsPath(wp) = loc {
                        self.deferred_ui = Some(DeferredUiAction::OpenTerminalHere(wp));
                    }
                }
                _ => {}
            },
            PopupKind::BreadcrumbChildren(locs) => {
                if cmd >= IDM_BASE_BREAD_CHILD {
                    let idx = (cmd - IDM_BASE_BREAD_CHILD) as usize;
                    if let Some(loc) = locs.get(idx).cloned() {
                        self.start_navigation(self.active_tab, loc, None, None);
                    }
                }
            }
            PopupKind::ColumnHeader {
                clicked_col,
                quick_cols,
            } => {
                let total_rows = self
                    .active_tab()
                    .committed
                    .as_ref()
                    .map(|v| v.ordered_indices.len())
                    .unwrap_or(0);
                if cmd == IDM_COL_SIZE_ONE {
                    if let Some(ci) = clicked_col
                        && let Some(canon) = self
                            .listview
                            .column_at(ci)
                            .map(|c| c.canonical_name.clone())
                        && let Some(w_dip) =
                            self.listview
                                .auto_size_column_dip(ci, total_rows, self.dpi.dpi)
                    {
                        self.settings.column_widths_dip.insert(canon, w_dip);
                        match self.listview.column_at(ci).map(|c| &c.kind) {
                            Some(ActiveColumnKind::Builtin(BuiltinColumn::Name)) => {
                                self.settings.col_widths_dip[0] = w_dip;
                            }
                            Some(ActiveColumnKind::Builtin(BuiltinColumn::DateModified)) => {
                                self.settings.col_widths_dip[1] = w_dip;
                            }
                            Some(ActiveColumnKind::Builtin(BuiltinColumn::Type)) => {
                                self.settings.col_widths_dip[2] = w_dip;
                            }
                            Some(ActiveColumnKind::Builtin(BuiltinColumn::Size)) => {
                                self.settings.col_widths_dip[3] = w_dip;
                            }
                            _ => {}
                        }
                        self.dirty_settings.col_widths_dip = true;
                        self.request_settings_save();
                        self.layout_children();
                    }
                } else if cmd == IDM_COL_SIZE_ALL {
                    let fitted = self
                        .listview
                        .auto_size_all_columns_dip(total_rows, self.dpi.dpi);
                    for (idx, (canon, w_dip)) in fitted.into_iter().enumerate() {
                        self.settings.column_widths_dip.insert(canon, w_dip);
                        if let Some(col) = self.listview.column_at(idx) {
                            match col.kind {
                                ActiveColumnKind::Builtin(BuiltinColumn::Name) => {
                                    self.settings.col_widths_dip[0] = w_dip;
                                }
                                ActiveColumnKind::Builtin(BuiltinColumn::DateModified) => {
                                    self.settings.col_widths_dip[1] = w_dip;
                                }
                                ActiveColumnKind::Builtin(BuiltinColumn::Type) => {
                                    self.settings.col_widths_dip[2] = w_dip;
                                }
                                ActiveColumnKind::Builtin(BuiltinColumn::Size) => {
                                    self.settings.col_widths_dip[3] = w_dip;
                                }
                                _ => {}
                            }
                        }
                    }
                    self.dirty_settings.col_widths_dip = true;
                    self.request_settings_save();
                    self.layout_children();
                } else if cmd == IDM_COL_MORE {
                    self.deferred_ui = Some(DeferredUiAction::ShowChooseDetails);
                } else if cmd >= IDM_COL_TOGGLE_BASE {
                    let idx = (cmd - IDM_COL_TOGGLE_BASE) as usize;
                    if let Some(canon) = quick_cols.get(idx) {
                        let mut cols = self.settings.effective_details_columns();
                        if let Some(pos) = cols.iter().position(|c| c.eq_ignore_ascii_case(canon)) {
                            if pos > 0 {
                                cols.remove(pos);
                            }
                        } else {
                            cols.push(canon.clone());
                        }
                        self.apply_details_columns(cols);
                    }
                }
            }
            PopupKind::RightDrag(payload) => match cmd {
                IDM_DRAG_COPY => {
                    self.dispatch_transfer(
                        payload.sources,
                        payload.dest,
                        false,
                        payload.data_object,
                    );
                }
                IDM_DRAG_MOVE => {
                    self.dispatch_transfer(
                        payload.sources,
                        payload.dest,
                        true,
                        payload.data_object,
                    );
                }
                IDM_DRAG_LINK => {
                    self.perform_link_drop(&payload.sources, &payload.dest);
                }
                _ => {}
            },
        }
    }

    fn dispatch_menu_id(&mut self, cmd: u32) {
        match cmd {
            IDM_CMD_NEWFOLDER => self.execute_command(Command::NewFolder),
            IDM_CMD_NEW_TEXT_FILE => self.execute_command(Command::NewTextFile),
            IDM_CMD_CUT => self.execute_command(Command::Cut),
            IDM_CMD_COPY => self.execute_command(Command::Copy),
            IDM_CMD_PASTE => self.execute_command(Command::Paste),
            IDM_CMD_PASTE_INTO => self.execute_command(Command::PasteIntoFolder),
            IDM_CMD_PASTE_SHORTCUT => self.execute_command(Command::PasteShortcut),
            IDM_CMD_CREATE_SHORTCUT => self.execute_command(Command::CreateShortcut),
            IDM_CMD_RENAME => self.execute_command(Command::Rename),
            IDM_CMD_MULTI_RENAME => self.execute_command(Command::MultiRename),
            IDM_CMD_DELETE => {
                let cmd = if is_key_down(VK_SHIFT.0 as i32) {
                    Command::DeletePermanent
                } else {
                    Command::DeleteRecycle
                };
                self.execute_command(cmd);
            }
            IDM_CMD_REFRESH => self.execute_command(Command::Refresh),
            IDM_CMD_FORWARD => self.execute_command(Command::Forward),
            IDM_CMD_OPEN => self.execute_command(Command::OpenFocused),
            IDM_CMD_OPEN_TAB => self.execute_command(Command::OpenFocusedFolderInNewTab),
            IDM_CMD_OPEN_WIN => self.execute_command(Command::OpenFocusedFolderInNewWindow),
            IDM_CMD_PIN => self.execute_command(Command::TogglePinCurrentOrFocused),
            IDM_CMD_PIN_FOCUSED => self.toggle_pin_focused_folder(),
            IDM_CMD_COPYPATH => self.execute_command(Command::CopyAsPath),
            IDM_CMD_COPY_NAMES => self.execute_command(Command::CopyNames),
            IDM_CMD_QUICK_DUPLICATE => self.execute_command(Command::QuickDuplicate),
            IDM_CMD_UNDO => self.execute_command(Command::Undo),
            IDM_CMD_REDO => self.execute_command(Command::Redo),
            IDM_CMD_PROPS => self.execute_command(Command::Properties),
            IDM_CMD_WIN_PROPS => self.execute_command(Command::WindowsProperties),
            IDM_CMD_SHELL_MORE => self.execute_command(Command::ShellMoreOptions),
            IDM_CMD_RUN => self.execute_command(Command::RunFile),
            IDM_CMD_RUN_AS_ADMIN => self.execute_command(Command::RunAsAdmin),
            IDM_CMD_DISCONNECT_DRIVE => self.execute_command(Command::DisconnectDrive),
            IDM_CMD_RECYCLE_BIN_PROPS => self.execute_command(Command::OpenRecycleBinProperties),
            IDM_CMD_FOLDER_SIZES => self.execute_command(Command::ComputeFolderSizes),
            IDM_CMD_INVERT_SEL => self.execute_command(Command::InvertSelection),
            IDM_CMD_SELECT_PATTERN => self.execute_command(Command::SelectByPattern),
            IDM_CMD_LIGHTPAD => self.execute_command(Command::OpenInLightPad),
            IDM_CMD_LIGHTFRAME => self.execute_command(Command::OpenInLightFrame),
            IDM_CMD_LP_CONFIG => self.execute_command(Command::ConfigureLightPad),
            IDM_CMD_LF_CONFIG => self.execute_command(Command::ConfigureLightFrame),
            IDM_CMD_DEFAULT_EXPLORER => self.execute_command(Command::ConfigureDefaultExplorer),
            IDM_CMD_EVERYTHING => self.execute_command(Command::OpenInEverything),
            IDM_CMD_EV_CHOOSE => self.execute_command(Command::ConfigureEverything),
            IDM_CMD_UPDATE_CHECK => self.execute_command(Command::CheckForUpdates),
            IDM_CMD_UPDATE_INSTALL => self.execute_command(Command::InstallUpdate),
            IDM_CMD_CHANNEL_STABLE => {
                self.execute_command(Command::SetUpdateChannel(UpdateChannel::Stable))
            }
            IDM_CMD_CHANNEL_PREVIEW => {
                self.execute_command(Command::SetUpdateChannel(UpdateChannel::Preview))
            }
            IDM_CMD_ABOUT => self.execute_command(Command::About),
            IDM_CMD_MOVE_TO => self.execute_command(Command::MoveSelectedTo),
            IDM_CMD_COPY_TO => self.execute_command(Command::CopySelectedTo),
            IDM_CMD_OPEN_WITH => self.execute_command(Command::OpenWithDialog),
            IDM_CMD_COPY_REL_PATH => self.execute_command(Command::CopyRelativePath),
            IDM_CMD_OPEN_TERMINAL => self.execute_command(Command::OpenTerminalHere),
            IDM_CMD_SHOW_EXPLORER => self.execute_command(Command::ShowInExplorer),
            IDM_CMD_OPEN_FILE_LOCATION => self.execute_command(Command::OpenFileLocation),
            IDM_CMD_RECYCLE_RESTORE => self.execute_command(Command::RestoreSelectedFromRecycle),
            IDM_CMD_RECYCLE_RESTORE_ALL => self.execute_command(Command::RestoreAllFromRecycle),
            IDM_CMD_RECYCLE_DELETE => self.execute_command(Command::DeleteSelectedFromRecycle),
            IDM_CMD_RECYCLE_EMPTY => self.execute_command(Command::EmptyRecycleBin),
            IDM_CMD_QUICKLOOK => self.execute_command(Command::ToggleQuickLook),
            IDM_CMD_COMPRESS_ZIP => self.execute_command(Command::CompressToZip),
            IDM_CMD_COMPRESS_7Z => self.execute_command(Command::CompressTo7z),
            IDM_CMD_EXTRACT_HERE => self.execute_command(Command::ExtractHere),
            IDM_CMD_EXTRACT_SUBFOLDER => self.execute_command(Command::ExtractToSubfolder),
            IDM_CMD_EXTRACT_TO => self.execute_command(Command::ExtractToFolder),
            IDM_SORT_NAME => self.execute_command(Command::SortBy(SortColumn::Name)),
            IDM_SORT_DATE => self.execute_command(Command::SortBy(SortColumn::DateModified)),
            IDM_SORT_TYPE => self.execute_command(Command::SortBy(SortColumn::Type)),
            IDM_SORT_SIZE => self.execute_command(Command::SortBy(SortColumn::Size)),
            IDM_SORT_CREATED => self.execute_command(Command::SortBy(SortColumn::DateCreated)),
            IDM_SORT_ACCESSED => self.execute_command(Command::SortBy(SortColumn::DateAccessed)),
            IDM_SORT_ATTRS => self.execute_command(Command::SortBy(SortColumn::Attributes)),
            IDM_SORT_EXT => self.execute_command(Command::SortBy(SortColumn::Extension)),
            IDM_SORT_FOLDER => self.execute_command(Command::SortBy(SortColumn::Folder)),
            IDM_SORT_ASC => self.set_sort_direction(SortDirection::Ascending),
            IDM_SORT_DESC => self.set_sort_direction(SortDirection::Descending),
            IDM_VIEW_HIDDEN => self.execute_command(Command::ToggleHidden),
            IDM_VIEW_PROTECTED_OS => self.execute_command(Command::ToggleProtectedSystem),
            IDM_VIEW_SYNC_TREE => self.execute_command(Command::SyncTreeToFolder),
            IDM_VIEW_CONFIRM_RECYCLE => {
                self.settings.confirm_recycle_delete = !self.settings.confirm_recycle_delete;
                self.dirty_settings.confirm_recycle_delete = true;
                self.request_settings_save();
            }
            IDM_VIEW_CLIPBOARD_FOLDER => {
                self.settings.offer_clipboard_folder = !self.settings.offer_clipboard_folder;
                self.dirty_settings.offer_clipboard_folder = true;
                if !self.settings.offer_clipboard_folder {
                    self.set_clipboard_offer(None);
                }
                self.request_settings_save();
            }
            IDM_VIEW_REOPEN_TABS => {
                self.settings.reopen_previous_tabs = !self.settings.reopen_previous_tabs;
                self.dirty_settings.session_tabs = true;
                self.request_settings_save();
            }
            IDM_VIEW_COMPACT => self.execute_command(Command::ToggleCompactRows),
            IDM_VIEW_DETAILS => {
                self.execute_command(Command::SetFolderView(FolderViewMode::Detailed))
            }
            IDM_VIEW_LIST => self.execute_command(Command::SetFolderView(FolderViewMode::List)),
            IDM_VIEW_SMALL => {
                self.execute_command(Command::SetFolderView(FolderViewMode::SmallIcons))
            }
            IDM_VIEW_THUMBS => {
                self.execute_command(Command::SetFolderView(FolderViewMode::Thumbnails))
            }
            IDM_CMD_EJECT => {
                if let Some((_, path)) = self.focused_row_target() {
                    self.queue_eject(path);
                }
            }
            IDM_RECENT_OP_CLEAR => {
                self.recent_ops.clear();
            }
            IDM_CMD_COMMAND_PALETTE => {
                self.execute_command(Command::OpenCommandPalette);
            }
            id if (IDM_RECENT_OP_BASE..IDM_RECENT_OP_BASE + MAX_RECENT_OP_HISTORY as u32)
                .contains(&id) =>
            {
                let idx = (id - IDM_RECENT_OP_BASE) as usize;
                if let Some(rec) = self.recent_ops.get(idx).cloned() {
                    if !rec.has_issues
                        && let Some((dest_dir, keys)) = rec.reveal_target
                    {
                        self.reveal_transfer_targets(dest_dir, keys);
                    } else {
                        self.deferred_ui = Some(DeferredUiAction::ShowRecentOpDetail {
                            summary: rec.summary,
                            detail: rec.detail,
                            reveal_target: rec.reveal_target,
                        });
                    }
                }
            }
            _ => {}
        }
    }
}

fn button_menu_pt(hwnd: HWND, chrome: &ChromeLayout, target: ChromeTarget) -> POINT {
    if let Some(b) = chrome.buttons.iter().find(|b| b.target == target) {
        client_pt_to_screen(hwnd, b.rect.left, b.rect.bottom)
    } else {
        client_pt_to_screen(hwnd, 40, 120)
    }
}

fn client_pt_to_screen(hwnd: HWND, x: i32, y: i32) -> POINT {
    let mut pt = POINT { x, y };
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut pt);
    }
    pt
}

fn is_runas_executable(path: &WidePath) -> bool {
    matches!(
        file_ext_lower(path).as_str(),
        "exe" | "msi" | "bat" | "cmd" | "ps1" | "msc"
    )
}

/// Types whose default verb runs them. PowerShell scripts are excluded: theirs opens an editor.
fn is_runnable_file(path: &WidePath) -> bool {
    is_runas_executable(path) && file_ext_lower(path) != "ps1"
}

pub(super) fn append_run_actions(items: &mut Vec<PopupMenuEntry>, path: &WidePath) {
    if is_runnable_file(path) {
        items.push(PopupMenuItem::new(IDM_CMD_RUN, "Run").glyph(0xE768).into());
    }
    if is_runas_executable(path) {
        items.push(
            PopupMenuItem::new(IDM_CMD_RUN_AS_ADMIN, "Run as administrator")
                .glyph(0xEA18)
                .into(),
        );
    }
}

pub(super) fn append_tree_folder_actions(
    items: &mut Vec<PopupMenuEntry>,
    lf_avail: bool,
    lf_icon: Option<isize>,
    ev_avail: bool,
    ev_icon: Option<isize>,
) {
    if lf_avail {
        items.push(
            PopupMenuItem::new(IDM_TREE_LIGHTFRAME, "Open folder in LightFrame")
                .app_icon(lf_icon, 0xEB9F)
                .into(),
        );
    }
    if ev_avail {
        items.push(
            PopupMenuItem::new(IDM_TREE_EVERYTHING, "Open folder in Everything")
                .app_icon(ev_icon, 0xE721)
                .into(),
        );
    }
    items.push(
        PopupMenuItem::new(IDM_TREE_OPEN_TERMINAL, "Open terminal here")
            .glyph(0xE756)
            .into(),
    );
    items.push(
        PopupMenuItem::new(IDM_TREE_COPY_PATH, "Copy folder path")
            .glyph(0xE71B)
            .into(),
    );
    items.push(
        PopupMenuItem::new(IDM_TREE_SHOW_EXPLORER, "Show in File Explorer")
            .glyph(0xEC50)
            .into(),
    );
    items.push(
        PopupMenuItem::new(IDM_TREE_PROPS, "Properties")
            .glyph(0xE946)
            .into(),
    );
}
