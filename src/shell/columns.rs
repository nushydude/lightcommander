use crate::model::location::WidePath;
use crate::model::sort::SortColumn;
use std::collections::HashSet;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Shell::PropertiesSystem::{
    GPS_DEFAULT, GPS_FASTPROPERTIESONLY, IPropertyDescription, IPropertyDescriptionList,
    IPropertyStore, PDEF_COLUMN, PDFF_DEFAULT, PDVF_RIGHTALIGN, PSEnumeratePropertyDescriptions,
    PSFormatForDisplayAlloc, PSGetPropertyDescriptionByName, SHGetPropertyStoreFromParsingName,
};
use windows::core::{Interface, PCWSTR, PWSTR};

pub const COL_NAME: &str = "System.ItemNameDisplay";
pub const COL_DATE_MODIFIED: &str = "System.DateModified";
pub const COL_TYPE: &str = "System.ItemTypeText";
pub const COL_SIZE: &str = "System.Size";
pub const COL_DATE_CREATED: &str = "System.DateCreated";
pub const COL_DATE_ACCESSED: &str = "System.DateAccessed";
pub const COL_ATTRIBUTES: &str = "System.FileAttributes";
pub const COL_EXTENSION: &str = "System.FileExtension";
pub const COL_FOLDER: &str = "LightCommander.Folder";

pub const DEFAULT_DETAILS_COLUMNS: &[&str] = &[COL_NAME, COL_DATE_MODIFIED, COL_TYPE, COL_SIZE];
pub const MAX_DETAILS_COLUMNS: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BuiltinColumn {
    Name,
    DateModified,
    Type,
    Size,
    DateCreated,
    DateAccessed,
    Attributes,
    Extension,
}

#[derive(Clone, Debug)]
pub struct ColumnDescriptor {
    pub canonical_name: String,
    pub display_name: String,
    pub default_width_dip: i32,
    pub right_align: bool,
    pub pkey: Option<PROPERTYKEY>,
}

pub fn builtin_column_for_canonical(name: &str) -> Option<BuiltinColumn> {
    if name.eq_ignore_ascii_case(COL_NAME) {
        Some(BuiltinColumn::Name)
    } else if name.eq_ignore_ascii_case(COL_DATE_MODIFIED) {
        Some(BuiltinColumn::DateModified)
    } else if name.eq_ignore_ascii_case(COL_TYPE) {
        Some(BuiltinColumn::Type)
    } else if name.eq_ignore_ascii_case(COL_SIZE) {
        Some(BuiltinColumn::Size)
    } else if name.eq_ignore_ascii_case(COL_DATE_CREATED) {
        Some(BuiltinColumn::DateCreated)
    } else if name.eq_ignore_ascii_case(COL_DATE_ACCESSED) {
        Some(BuiltinColumn::DateAccessed)
    } else if name.eq_ignore_ascii_case(COL_ATTRIBUTES) {
        Some(BuiltinColumn::Attributes)
    } else if name.eq_ignore_ascii_case(COL_EXTENSION) {
        Some(BuiltinColumn::Extension)
    } else {
        None
    }
}

pub fn builtin_sort_column(col: BuiltinColumn) -> SortColumn {
    match col {
        BuiltinColumn::Name => SortColumn::Name,
        BuiltinColumn::DateModified => SortColumn::DateModified,
        BuiltinColumn::Type => SortColumn::Type,
        BuiltinColumn::Size => SortColumn::Size,
        BuiltinColumn::DateCreated => SortColumn::DateCreated,
        BuiltinColumn::DateAccessed => SortColumn::DateAccessed,
        BuiltinColumn::Attributes => SortColumn::Attributes,
        BuiltinColumn::Extension => SortColumn::Extension,
    }
}

pub fn builtin_column_descriptors() -> Vec<ColumnDescriptor> {
    vec![
        ColumnDescriptor {
            canonical_name: COL_NAME.to_string(),
            display_name: "Name".to_string(),
            default_width_dip: 300,
            right_align: false,
            pkey: None,
        },
        ColumnDescriptor {
            canonical_name: COL_DATE_MODIFIED.to_string(),
            display_name: "Date modified".to_string(),
            default_width_dip: 170,
            right_align: false,
            pkey: None,
        },
        ColumnDescriptor {
            canonical_name: COL_TYPE.to_string(),
            display_name: "Type".to_string(),
            default_width_dip: 155,
            right_align: false,
            pkey: None,
        },
        ColumnDescriptor {
            canonical_name: COL_SIZE.to_string(),
            display_name: "Size".to_string(),
            default_width_dip: 95,
            right_align: true,
            pkey: None,
        },
        ColumnDescriptor {
            canonical_name: COL_DATE_CREATED.to_string(),
            display_name: "Date created".to_string(),
            default_width_dip: 170,
            right_align: false,
            pkey: None,
        },
        ColumnDescriptor {
            canonical_name: COL_DATE_ACCESSED.to_string(),
            display_name: "Date accessed".to_string(),
            default_width_dip: 170,
            right_align: false,
            pkey: None,
        },
        ColumnDescriptor {
            canonical_name: COL_ATTRIBUTES.to_string(),
            display_name: "Attributes".to_string(),
            default_width_dip: 85,
            right_align: false,
            pkey: None,
        },
        ColumnDescriptor {
            canonical_name: COL_EXTENSION.to_string(),
            display_name: "File extension".to_string(),
            default_width_dip: 85,
            right_align: false,
            pkey: None,
        },
    ]
}

fn builtin_default_meta(canonical: &str) -> Option<(i32, bool)> {
    match builtin_column_for_canonical(canonical)? {
        BuiltinColumn::Name => Some((300, false)),
        BuiltinColumn::DateModified | BuiltinColumn::DateCreated | BuiltinColumn::DateAccessed => {
            Some((170, false))
        }
        BuiltinColumn::Type => Some((155, false)),
        BuiltinColumn::Size => Some((95, true)),
        BuiltinColumn::Attributes | BuiltinColumn::Extension => Some((85, false)),
    }
}

pub fn normalize_details_columns(cols: &[String]) -> Vec<String> {
    let mut out = vec![COL_NAME.to_string()];
    let mut seen: HashSet<String> = HashSet::new();
    seen.insert(COL_NAME.to_ascii_lowercase());

    if cols.is_empty() {
        for &c in &DEFAULT_DETAILS_COLUMNS[1..] {
            out.push(c.to_string());
        }
        return out;
    }

    for raw in cols {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(COL_FOLDER) {
            continue;
        }
        let key = trimmed.to_ascii_lowercase();
        if !seen.insert(key) {
            continue;
        }
        if let Some(canonical_builtin) = canonical_case_for_builtin(trimmed) {
            out.push(canonical_builtin.to_string());
        } else {
            out.push(trimmed.to_string());
        }
        if out.len() >= MAX_DETAILS_COLUMNS {
            break;
        }
    }
    out
}

pub fn reorder_details_columns(
    cols: &[String],
    from_idx: usize,
    to_order: i32,
) -> Option<Vec<String>> {
    if cols.len() < 2 || from_idx == 0 || from_idx >= cols.len() || to_order < 0 {
        return None;
    }
    let target = (to_order as usize).clamp(1, cols.len() - 1);
    if target == from_idx {
        return None;
    }
    let mut out = cols.to_vec();
    let item = out.remove(from_idx);
    out.insert(target, item);
    Some(normalize_details_columns(&out))
}

fn canonical_case_for_builtin(name: &str) -> Option<&'static str> {
    Some(match builtin_column_for_canonical(name)? {
        BuiltinColumn::Name => COL_NAME,
        BuiltinColumn::DateModified => COL_DATE_MODIFIED,
        BuiltinColumn::Type => COL_TYPE,
        BuiltinColumn::Size => COL_SIZE,
        BuiltinColumn::DateCreated => COL_DATE_CREATED,
        BuiltinColumn::DateAccessed => COL_DATE_ACCESSED,
        BuiltinColumn::Attributes => COL_ATTRIBUTES,
        BuiltinColumn::Extension => COL_EXTENSION,
    })
}

pub fn format_file_attributes(attrs: u32) -> String {
    let mut s = String::with_capacity(8);
    if (attrs & 0x0001) != 0 {
        s.push('R');
    }
    if (attrs & 0x0002) != 0 {
        s.push('H');
    }
    if (attrs & 0x0004) != 0 {
        s.push('S');
    }
    if (attrs & 0x0020) != 0 {
        s.push('A');
    }
    if (attrs & 0x0800) != 0 {
        s.push('C');
    }
    if (attrs & 0x4000) != 0 {
        s.push('E');
    }
    if (attrs & 0x1000) != 0 {
        s.push('O');
    }
    s
}

struct ComStaGuard(bool);
impl ComStaGuard {
    fn enter() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self(hr.is_ok())
    }
}
impl Drop for ComStaGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

unsafe fn take_cotask_pwstr(pw: PWSTR) -> Option<String> {
    if pw.is_null() {
        return None;
    }
    let s = unsafe { pw.to_string() }.ok();
    unsafe {
        CoTaskMemFree(Some(pw.0 as *const _));
    }
    s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn descriptor_from_prop_desc(desc: &IPropertyDescription) -> Option<ColumnDescriptor> {
    let canonical = unsafe { take_cotask_pwstr(desc.GetCanonicalName().ok()?) }?;
    let display = unsafe { take_cotask_pwstr(desc.GetDisplayName().ok()?) }?;
    if canonical.eq_ignore_ascii_case(COL_FOLDER) {
        return None;
    }
    let mut pkey = PROPERTYKEY::default();
    let has_pkey = unsafe { desc.GetPropertyKey(&mut pkey) }.is_ok();
    let default_chars = unsafe { desc.GetDefaultColumnWidth() }.unwrap_or(18) as i32;
    let flags = unsafe { desc.GetViewFlags() }.unwrap_or_default();

    let (default_width_dip, right_align) = if let Some((bw, br)) = builtin_default_meta(&canonical)
    {
        (bw, br)
    } else {
        (
            (default_chars * 8).clamp(70, 320),
            (flags.0 & PDVF_RIGHTALIGN.0) != 0,
        )
    };
    Some(ColumnDescriptor {
        canonical_name: canonical,
        display_name: display,
        default_width_dip,
        right_align,
        pkey: if has_pkey { Some(pkey) } else { None },
    })
}

pub fn enumerate_os_column_descriptors() -> Vec<ColumnDescriptor> {
    let _com = ComStaGuard::enter();
    let mut out: Vec<ColumnDescriptor> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut raw_list: *mut core::ffi::c_void = std::ptr::null_mut();
    if unsafe {
        PSEnumeratePropertyDescriptions(PDEF_COLUMN, &IPropertyDescriptionList::IID, &mut raw_list)
    }
    .is_ok()
        && !raw_list.is_null()
    {
        let list = unsafe { IPropertyDescriptionList::from_raw(raw_list) };
        let count = unsafe { list.GetCount() }.unwrap_or(0);
        for idx in 0..count {
            let Ok(desc) = (unsafe { list.GetAt::<IPropertyDescription>(idx) }) else {
                continue;
            };
            let Some(item) = descriptor_from_prop_desc(&desc) else {
                continue;
            };
            let key = item.canonical_name.to_ascii_lowercase();
            if seen.insert(key) {
                out.push(item);
            }
        }
    }

    for fallback in builtin_column_descriptors() {
        let key = fallback.canonical_name.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(fallback);
        }
    }

    out.sort_by(|a, b| {
        a.display_name
            .to_ascii_lowercase()
            .cmp(&b.display_name.to_ascii_lowercase())
            .then_with(|| a.canonical_name.cmp(&b.canonical_name))
    });
    out
}

pub fn resolve_descriptor_by_canonical(
    canonical: &str,
    catalog: &[ColumnDescriptor],
) -> ColumnDescriptor {
    if let Some(found) = catalog
        .iter()
        .find(|d| d.canonical_name.eq_ignore_ascii_case(canonical))
    {
        return found.clone();
    }
    if let Some(found) = builtin_column_descriptors()
        .into_iter()
        .find(|d| d.canonical_name.eq_ignore_ascii_case(canonical))
    {
        return found;
    }

    let _com = ComStaGuard::enter();
    let wide: Vec<u16> = canonical.encode_utf16().chain(Some(0)).collect();
    let mut raw_desc: *mut core::ffi::c_void = std::ptr::null_mut();
    if unsafe {
        PSGetPropertyDescriptionByName(
            PCWSTR(wide.as_ptr()),
            &IPropertyDescription::IID,
            &mut raw_desc,
        )
    }
    .is_ok()
        && !raw_desc.is_null()
    {
        let desc = unsafe { IPropertyDescription::from_raw(raw_desc) };
        if let Some(resolved) = descriptor_from_prop_desc(&desc) {
            return resolved;
        }
    }

    let fallback_label = canonical
        .rsplit('.')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(canonical)
        .to_string();
    ColumnDescriptor {
        canonical_name: canonical.to_string(),
        display_name: fallback_label,
        default_width_dip: 140,
        right_align: false,
        pkey: None,
    }
}

pub fn read_shell_properties_for_file(
    path: &WidePath,
    is_cloud: bool,
    props: &[(String, PROPERTYKEY)],
) -> Vec<(String, String)> {
    if props.is_empty() {
        return Vec::new();
    }
    let _com = ComStaGuard::enter();
    let flags = if is_cloud {
        GPS_FASTPROPERTIESONLY
    } else {
        GPS_DEFAULT
    };
    let path_z = path.to_wide_z();
    let Ok(store) = (unsafe {
        SHGetPropertyStoreFromParsingName::<_, _, IPropertyStore>(
            PCWSTR(path_z.as_ptr()),
            None,
            flags,
        )
    }) else {
        return props
            .iter()
            .map(|(c, _)| (c.clone(), String::new()))
            .collect();
    };

    let mut out = Vec::with_capacity(props.len());
    for (canonical, pkey) in props {
        let mut formatted = String::new();
        if let Ok(mut pv) = unsafe { store.GetValue(pkey) } {
            if let Ok(pw) = unsafe { PSFormatForDisplayAlloc(pkey, &pv, PDFF_DEFAULT) } {
                formatted = unsafe { take_cotask_pwstr(pw) }.unwrap_or_default();
            }
            unsafe {
                let _ = PropVariantClear(&mut pv);
            }
        }
        out.push((canonical.clone(), formatted));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_columns_enforces_name_first_dedups_and_caps() {
        let def = normalize_details_columns(&[]);
        assert_eq!(
            def,
            vec![
                COL_NAME.to_string(),
                COL_DATE_MODIFIED.to_string(),
                COL_TYPE.to_string(),
                COL_SIZE.to_string(),
            ]
        );

        let custom = vec![
            COL_DATE_CREATED.to_string(),
            "system.itemnamedisplay".to_string(),
            COL_SIZE.to_string(),
            "System.Size".to_string(),
            COL_FOLDER.to_string(),
            " ".to_string(),
        ];
        assert_eq!(
            normalize_details_columns(&custom),
            vec![
                COL_NAME.to_string(),
                COL_DATE_CREATED.to_string(),
                COL_SIZE.to_string(),
            ]
        );

        let many: Vec<String> = (0..40).map(|i| format!("System.Prop{i}")).collect();
        assert_eq!(normalize_details_columns(&many).len(), MAX_DETAILS_COLUMNS);
    }

    #[test]
    fn attributes_formatting_matches_flags() {
        assert_eq!(format_file_attributes(0), "");
        assert_eq!(format_file_attributes(0x01 | 0x02 | 0x04 | 0x20), "RHSA");
        assert_eq!(format_file_attributes(0x0800 | 0x1000), "CO");
    }

    #[test]
    fn os_property_catalog_contains_standard_windows_columns() {
        let cat = enumerate_os_column_descriptors();
        assert!(
            cat.iter()
                .any(|d| d.canonical_name.eq_ignore_ascii_case(COL_DATE_CREATED)),
            "expected System.DateCreated in Windows property catalog"
        );
        assert!(
            cat.iter()
                .any(|d| d.canonical_name.eq_ignore_ascii_case("System.Author")),
            "expected System.Author in Windows property catalog"
        );
        assert!(
            cat.iter()
                .any(|d| d.canonical_name.eq_ignore_ascii_case("System.Title")),
            "expected System.Title in Windows property catalog"
        );
    }

    #[test]
    fn reorder_details_columns_keeps_name_pinned_and_clamps_bounds() {
        let base = vec![
            COL_NAME.to_string(),
            COL_DATE_MODIFIED.to_string(),
            COL_TYPE.to_string(),
            COL_SIZE.to_string(),
        ];

        // Dragging right: Date modified (1) -> order 2
        assert_eq!(
            reorder_details_columns(&base, 1, 2),
            Some(vec![
                COL_NAME.to_string(),
                COL_TYPE.to_string(),
                COL_DATE_MODIFIED.to_string(),
                COL_SIZE.to_string(),
            ])
        );

        // Dragging right to end: Date modified (1) -> order 3
        assert_eq!(
            reorder_details_columns(&base, 1, 3),
            Some(vec![
                COL_NAME.to_string(),
                COL_TYPE.to_string(),
                COL_SIZE.to_string(),
                COL_DATE_MODIFIED.to_string(),
            ])
        );

        // Dragging left: Size (3) -> order 1
        assert_eq!(
            reorder_details_columns(&base, 3, 1),
            Some(vec![
                COL_NAME.to_string(),
                COL_SIZE.to_string(),
                COL_DATE_MODIFIED.to_string(),
                COL_TYPE.to_string(),
            ])
        );

        // Dropping left of Name (order 0) clamps to index 1 while keeping Name first
        assert_eq!(
            reorder_details_columns(&base, 3, 0),
            Some(vec![
                COL_NAME.to_string(),
                COL_SIZE.to_string(),
                COL_DATE_MODIFIED.to_string(),
                COL_TYPE.to_string(),
            ])
        );

        // Dropping past a trailing virtual column (order 99) clamps to cols.len() - 1
        assert_eq!(
            reorder_details_columns(&base, 1, 99),
            Some(vec![
                COL_NAME.to_string(),
                COL_TYPE.to_string(),
                COL_SIZE.to_string(),
                COL_DATE_MODIFIED.to_string(),
            ])
        );

        // Invalid, cancelled, no-op, and pinned Name drags return None
        assert_eq!(reorder_details_columns(&base, 0, 2), None);
        assert_eq!(reorder_details_columns(&base, 99, 1), None);
        assert_eq!(reorder_details_columns(&base, 2, -1), None);
        assert_eq!(reorder_details_columns(&base, 2, 2), None);
        assert_eq!(reorder_details_columns(&base, 1, 0), None);
    }
}
