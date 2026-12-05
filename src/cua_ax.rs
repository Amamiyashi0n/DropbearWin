#![cfg_attr(not(windows), allow(dead_code))]
//! Pure-Rust Windows UIAutomation (flat C API `uiautomationcore.dll`) & persistent CUA state.
//!
//! Provides element-indexed accessibility trees (`getAXState`), stateful line diffing,
//! multi-region screenshot coordinate mapping validation, and UIA pattern execution
//! (`Invoke`, `Value`, `Toggle`, `ExpandCollapse`, `SelectionItem`, `ScrollItem`, `TextRange`,
//! and `LegacyIAccessible` + Win32 `EM_SETSEL` fallback).

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

static LAST_MUTATION_EPOCH_MS: AtomicU64 = AtomicU64::new(0);
pub const POST_ACTION_SETTLE_MS: u64 = 120;
pub const MAX_UIA_TREE_DEPTH: usize = 18;
pub const MAX_UIA_TREE_ELEMENTS: usize = 1200;

pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AxElement {
    pub index: u32,
    pub role: String,
    pub localized_role: String,
    pub name: String,
    pub value: Option<String>,
    pub automation_id: Option<String>,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub enabled: bool,
    pub focused: bool,
    pub depth: usize,
    pub nav_path: Vec<usize>,
    pub exposed_actions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenshotRegionMeta {
    pub id: String,
    pub z_index: usize,
    pub hwnd: isize,
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Default)]
pub struct WindowCacheEntry {
    pub last_ax_text: Option<String>,
    pub elements: Vec<AxElement>,
    pub regions: Vec<ScreenshotRegionMeta>,
}

#[derive(Debug, Clone, Default)]
pub struct SessionCuaCache {
    pub last_mutation_epoch_ms: u64,
    pub windows: HashMap<isize, WindowCacheEntry>,
}

// Note: serde derive is not enabled in Cargo.toml (serde_json::Value is used directly).
// Implement lossless serde_json Value conversion manually so zero crate flags change.
impl AxElement {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "index": self.index,
            "role": self.role,
            "localized_role": self.localized_role,
            "name": self.name,
            "value": self.value,
            "automation_id": self.automation_id,
            "x": self.x,
            "y": self.y,
            "width": self.width,
            "height": self.height,
            "enabled": self.enabled,
            "focused": self.focused,
            "depth": self.depth,
            "nav_path": self.nav_path,
            "exposed_actions": self.exposed_actions,
        })
    }

    pub fn from_json(v: &serde_json::Value) -> Option<Self> {
        let raw_role = v.get("role")?.as_str()?;
        let norm_role = canonical_role_en(raw_role).to_string();
        let loc_role = v
            .get("localized_role")
            .and_then(|x| x.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| default_zh_for_role(&norm_role).to_string());
        Some(Self {
            index: v.get("index")?.as_u64()? as u32,
            role: norm_role,
            localized_role: loc_role,
            name: v.get("name")?.as_str()?.to_string(),
            value: v.get("value").and_then(|x| x.as_str()).map(|s| s.to_string()),
            automation_id: v
                .get("automation_id")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string()),
            x: v.get("x")?.as_i64()? as i32,
            y: v.get("y")?.as_i64()? as i32,
            width: v.get("width")?.as_i64()? as i32,
            height: v.get("height")?.as_i64()? as i32,
            enabled: v.get("enabled").and_then(|x| x.as_bool()).unwrap_or(true),
            focused: v.get("focused").and_then(|x| x.as_bool()).unwrap_or(false),
            depth: v.get("depth").and_then(|x| x.as_u64()).unwrap_or(0) as usize,
            nav_path: v
                .get("nav_path")
                .and_then(|x| x.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|n| n.as_u64().map(|u| u as usize))
                        .collect()
                })
                .unwrap_or_default(),
            exposed_actions: v
                .get("exposed_actions")
                .and_then(|x| x.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|s| s.as_str().map(|t| t.to_string()))
                        .collect()
                })
                .unwrap_or_default(),
        })
    }
}

impl ScreenshotRegionMeta {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "zIndex": self.z_index,
            "hwnd": self.hwnd,
            "originX": self.origin_x,
            "originY": self.origin_y,
            "width": self.width,
            "height": self.height,
        })
    }

    pub fn from_json(v: &serde_json::Value) -> Option<Self> {
        Some(Self {
            id: v.get("id")?.as_str()?.to_string(),
            z_index: v.get("zIndex")?.as_u64()? as usize,
            hwnd: v.get("hwnd").and_then(|x| x.as_i64()).unwrap_or(0) as isize,
            origin_x: v.get("originX")?.as_i64()? as i32,
            origin_y: v.get("originY")?.as_i64()? as i32,
            width: v.get("width")?.as_u64()? as u32,
            height: v.get("height")?.as_u64()? as u32,
        })
    }
}

fn cache_file_path(session_id: u32) -> PathBuf {
    let dir = crate::sftp::default_transfer_dir();
    let _ = fs::create_dir_all(&dir);
    dir.join(format!("dropbear-cua-state-s{}.json", session_id))
}

pub fn load_session_cache(session_id: u32) -> SessionCuaCache {
    let p = cache_file_path(session_id);
    let Ok(txt) = fs::read_to_string(&p) else {
        return SessionCuaCache::default();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&txt) else {
        return SessionCuaCache::default();
    };
    let mut cache = SessionCuaCache {
        last_mutation_epoch_ms: val
            .get("last_mutation_epoch_ms")
            .and_then(|n| n.as_u64())
            .unwrap_or(0),
        windows: HashMap::new(),
    };
    if let Some(wins) = val.get("windows").and_then(|w| w.as_object()) {
        for (k, entry_val) in wins {
            if let Ok(hwnd) = k.parse::<isize>() {
                let last_ax_text = entry_val
                    .get("last_ax_text")
                    .and_then(|s| s.as_str())
                    .map(|s| s.to_string());
                let elements = entry_val
                    .get("elements")
                    .and_then(|a| a.as_array())
                    .map(|arr| arr.iter().filter_map(AxElement::from_json).collect())
                    .unwrap_or_default();
                let regions = entry_val
                    .get("regions")
                    .and_then(|a| a.as_array())
                    .map(|arr| arr.iter().filter_map(ScreenshotRegionMeta::from_json).collect())
                    .unwrap_or_default();
                cache.windows.insert(
                    hwnd,
                    WindowCacheEntry {
                        last_ax_text,
                        elements,
                        regions,
                    },
                );
            }
        }
    }
    cache
}

pub fn save_session_cache(session_id: u32, cache: &SessionCuaCache) {
    let mut wins_map = serde_json::Map::new();
    for (hwnd, entry) in &cache.windows {
        let els: Vec<serde_json::Value> = entry.elements.iter().map(|e| e.to_json()).collect();
        let regs: Vec<serde_json::Value> = entry.regions.iter().map(|r| r.to_json()).collect();
        wins_map.insert(
            hwnd.to_string(),
            serde_json::json!({
                "last_ax_text": entry.last_ax_text,
                "elements": els,
                "regions": regs,
            }),
        );
    }
    let root = serde_json::json!({
        "last_mutation_epoch_ms": cache.last_mutation_epoch_ms,
        "windows": wins_map,
    });
    if let Ok(s) = serde_json::to_string(&root) {
        let _ = fs::write(cache_file_path(session_id), s);
    }
}

pub fn record_mutation(session_id: u32) {
    let now = now_epoch_ms();
    LAST_MUTATION_EPOCH_MS.store(now, Ordering::Relaxed);
    let mut cache = load_session_cache(session_id);
    cache.last_mutation_epoch_ms = now;
    save_session_cache(session_id, &cache);
}

pub fn wait_post_action_settle(session_id: u32) {
    let mem_ts = LAST_MUTATION_EPOCH_MS.load(Ordering::Relaxed);
    let disk_ts = load_session_cache(session_id).last_mutation_epoch_ms;
    let last_ts = mem_ts.max(disk_ts);
    if last_ts == 0 {
        return;
    }
    let now = now_epoch_ms();
    if now >= last_ts {
        let elapsed = now - last_ts;
        if elapsed < POST_ACTION_SETTLE_MS {
            std::thread::sleep(Duration::from_millis(POST_ACTION_SETTLE_MS - elapsed));
        }
    }
}

pub fn validate_exposed_secondary_action(el: &AxElement, action: &str) -> Result<String, String> {
    let trimmed = action.trim();
    if trimmed.is_empty() {
        return Err("secondary action name must be non-empty".to_string());
    }
    let canonical = match trimmed.to_ascii_lowercase().as_str() {
        "invoke" | "press" => "Invoke",
        "toggle" => "Toggle",
        "expand" => "Expand",
        "collapse" => "Collapse",
        "select" => "Select",
        "addtoselection" | "add_to_selection" => "AddToSelection",
        "removefromselection" | "remove_from_selection" => "RemoveFromSelection",
        "scrollintoview" | "scroll_into_view" => "ScrollIntoView",
        "defaultaction" | "default" | "dodefaultaction" => "DefaultAction",
        _ => {
            return Err(format!(
                "secondary action '{}' is not exposed on element [{}] (exposed actions: {:?})",
                trimmed, el.index, el.exposed_actions
            ));
        }
    };
    if el.exposed_actions.iter().any(|a| a.eq_ignore_ascii_case(canonical)) {
        Ok(canonical.to_string())
    } else {
        Err(format!(
            "secondary action '{}' is not exposed on element [{}] (exposed actions: {:?})",
            trimmed, el.index, el.exposed_actions
        ))
    }
}

/// Resolve a relative coordinate `(rx, ry)` against cached screenshot regions for `hwnd`,
/// enforcing the exact Windows CUA multi-region `screenshotId` rules.
pub fn resolve_region_coord(
    regions: &[ScreenshotRegionMeta],
    window_fallback_origin: (i32, i32),
    rx: i32,
    ry: i32,
    screenshot_id: Option<&str>,
) -> Result<(i32, i32), String> {
    if let Some(id) = screenshot_id {
        let found = regions.iter().find(|r| r.id == id).ok_or_else(|| {
            format!(
                "screenshotId '{}' is absent from the latest screenshot observation (available: [{}])",
                id,
                regions.iter().map(|r| r.id.as_str()).collect::<Vec<_>>().join(", ")
            )
        })?;
        return Ok((found.origin_x + rx, found.origin_y + ry));
    }
    if regions.len() > 1 {
        return Err(format!(
            "multiple screenshot regions ({}) are active; pass screenshotId (one of: [{}])",
            regions.len(),
            regions.iter().map(|r| r.id.as_str()).collect::<Vec<_>>().join(", ")
        ));
    }
    if let Some(single) = regions.first() {
        Ok((single.origin_x + rx, single.origin_y + ry))
    } else {
        Ok((window_fallback_origin.0 + rx, window_fallback_origin.1 + ry))
    }
}

/// Format AX elements into the official CUA indexed accessibility tree string (`src\accessibility.rs`).
pub fn format_ax_tree_with_app(
    window_title: &str,
    app_name: &str,
    hwnd: isize,
    elements: &[AxElement],
) -> String {
    let app_disp = if app_name.trim().is_empty() { "unknown" } else { app_name.trim() };
    let mut out = format!("Window: {:?}, App: {} (hwnd={}).\n", window_title, app_disp, hwnd);
    if let Some(focused_el) = elements.iter().find(|e| e.focused) {
        out.push_str(&format!("The focused UI element is {}.\n", focused_el.index));
    }
    for el in elements {
        let indent = "  ".repeat(el.depth.min(20));
        let role_en = canonical_role_en(&el.role);
        let loc = if el.localized_role.trim().is_empty() || el.localized_role.eq_ignore_ascii_case(role_en) {
            if role_en == "document" { "文档" } else { default_zh_for_role(role_en) }
        } else {
            el.localized_role.trim()
        };
        let clean_name = el.name.replace(['\r', '\n', '\t'], " ").split_whitespace().collect::<Vec<_>>().join(" ");
        let mut line = format!("{}{} {} ({})", indent, el.index, role_en, loc);
        if !clean_name.is_empty() {
            line.push(' ');
            line.push_str(&clean_name);
        }
        if !el.enabled {
            line.push_str(" [disabled]");
        }
        line.push('\n');
        out.push_str(&line);

        let meta_indent = format!("{}  ", indent);
        if let Some(ref val) = el.value {
            let trimmed_val = val.trim_matches('\0').trim_end_matches(['\r', '\n']);
            if !trimmed_val.is_empty() && trimmed_val != clean_name {
                let clipped: String = trimmed_val.chars().take(500).collect();
                if role_en == "document" || clipped.contains('\n') {
                    out.push_str(&format!("{}Document text: ```\n{}\n```\n", meta_indent, clipped));
                } else {
                    out.push_str(&format!("{}Value: {}\n", meta_indent, clipped));
                }
            }
        }
        if !el.exposed_actions.is_empty() {
            out.push_str(&format!("{}Secondary Actions: {}\n", meta_indent, el.exposed_actions.join(", ")));
        }
        if let Some(ref aid) = el.automation_id {
            let clean_aid = aid.trim();
            if !clean_aid.is_empty() {
                out.push_str(&format!("{}ID: {}\n", meta_indent, clean_aid));
            }
        }
    }
    out
}

#[allow(dead_code)]
pub fn format_ax_tree(window_title: &str, hwnd: isize, elements: &[AxElement]) -> String {
    format_ax_tree_with_app(window_title, "app.exe", hwnd, elements)
}

/// Compute compact line diff between previous and current AX state strings.
pub fn diff_ax_state(prev: &str, curr: &str) -> String {
    if prev == curr {
        return "(AX state unchanged since previous observation)\n".to_string();
    }
    let prev_lines: Vec<&str> = prev.lines().collect();
    let curr_lines: Vec<&str> = curr.lines().collect();
    let prev_set: std::collections::HashSet<&str> = prev_lines.iter().copied().collect();
    let curr_set: std::collections::HashSet<&str> = curr_lines.iter().copied().collect();

    let removed: Vec<&str> = prev_lines.iter().copied().filter(|l| !curr_set.contains(l)).collect();
    let added: Vec<&str> = curr_lines.iter().copied().filter(|l| !prev_set.contains(l)).collect();

    // If >60% changed, return full state for clarity
    if added.len() + removed.len() > curr_lines.len() {
        return curr.to_string();
    }
    let mut out = String::from("(AX state diff; pass disableDiffing: true for full tree)\n");
    if let Some(header) = curr_lines.first() {
        out.push_str(header);
        out.push('\n');
    }
    for r in removed.into_iter().take(60) {
        out.push_str("- ");
        out.push_str(r);
        out.push('\n');
    }
    for a in added.into_iter().take(120) {
        out.push_str("+ ");
        out.push_str(a);
        out.push('\n');
    }
    out
}

pub fn control_type_info(ctrl_id: i32) -> (&'static str, &'static str) {
    match ctrl_id {
        50000 => ("button", "按钮"),
        50001 => ("calendar", "日历"),
        50002 => ("checkbox", "复选框"),
        50003 => ("combo box", "组合框"),
        50004 => ("text field", "编辑"),
        50005 => ("hyperlink", "超链接"),
        50006 => ("image", "图像"),
        50007 => ("list item", "列表项目"),
        50008 => ("list", "列表"),
        50009 => ("menu", "菜单"),
        50010 => ("menu bar", "菜单栏"),
        50011 => ("menu item", "菜单项"),
        50012 => ("progress bar", "进度栏"),
        50013 => ("radio button", "单选按钮"),
        50014 => ("scroll bar", "滚动条"),
        50015 => ("slider", "滑块"),
        50016 => ("spinner", "微调框"),
        50017 => ("status bar", "状态栏"),
        50018 => ("tab", "选项卡"),
        50019 => ("tab item", "选项卡项目"),
        50020 => ("text", "文本"),
        50021 => ("toolbar", "工具栏"),
        50022 => ("tooltip", "工具提示"),
        50023 => ("tree", "树"),
        50024 => ("tree item", "树项目"),
        50025 => ("custom", "自定义"),
        50026 => ("group", "组"),
        50027 => ("thumb", "滑块柄"),
        50028 => ("data grid", "数据网格"),
        50029 => ("data item", "数据项"),
        50030 => ("document", "文档"),
        50031 => ("split button", "拆分按钮"),
        50032 => ("window", "窗口"),
        50033 => ("pane", "窗格"),
        50034 => ("header", "标题"),
        50035 => ("header item", "标题项"),
        50036 => ("table", "表格"),
        50037 => ("title bar", "标题栏"),
        50038 => ("separator", "分隔符"),
        50039 => ("semantic zoom", "语义缩放"),
        50040 => ("app bar", "应用栏"),
        _ => ("element", "元素"),
    }
}

#[allow(dead_code)]
pub fn control_type_name(ctrl_id: i32) -> &'static str {
    control_type_info(ctrl_id).0
}

pub fn canonical_role_en(role: &str) -> &'static str {
    match role.trim().to_ascii_lowercase().as_str() {
        "button" => "button",
        "calendar" => "calendar",
        "checkbox" | "check box" => "checkbox",
        "combobox" | "combo box" => "combo box",
        "edit" | "text field" | "textfield" => "text field",
        "hyperlink" | "link" => "hyperlink",
        "image" => "image",
        "listitem" | "list item" => "list item",
        "list" => "list",
        "menu" => "menu",
        "menubar" | "menu bar" => "menu bar",
        "menuitem" | "menu item" => "menu item",
        "progressbar" | "progress bar" => "progress bar",
        "radiobutton" | "radio button" => "radio button",
        "scrollbar" | "scroll bar" => "scroll bar",
        "slider" => "slider",
        "spinner" => "spinner",
        "statusbar" | "status bar" => "status bar",
        "tab" => "tab",
        "tabitem" | "tab item" => "tab item",
        "text" => "text",
        "toolbar" | "tool bar" => "toolbar",
        "tooltip" | "tool tip" => "tooltip",
        "tree" => "tree",
        "treeitem" | "tree item" => "tree item",
        "custom" => "custom",
        "group" => "group",
        "thumb" => "thumb",
        "datagrid" | "data grid" => "data grid",
        "dataitem" | "data item" => "data item",
        "document" => "document",
        "splitbutton" | "split button" => "split button",
        "window" => "window",
        "pane" => "pane",
        "header" => "header",
        "headeritem" | "header item" => "header item",
        "table" => "table",
        "titlebar" | "title bar" => "title bar",
        "separator" => "separator",
        "semanticzoom" | "semantic zoom" => "semantic zoom",
        "appbar" | "app bar" => "app bar",
        _ => "element",
    }
}

pub fn default_zh_for_role(role_en: &str) -> &'static str {
    match canonical_role_en(role_en) {
        "button" => "按钮",
        "calendar" => "日历",
        "checkbox" => "复选框",
        "combo box" => "组合框",
        "text field" => "编辑",
        "hyperlink" => "超链接",
        "image" => "图像",
        "list item" => "列表项目",
        "list" => "列表",
        "menu" => "菜单",
        "menu bar" => "菜单栏",
        "menu item" => "菜单项",
        "progress bar" => "进度栏",
        "radio button" => "单选按钮",
        "scroll bar" => "滚动条",
        "slider" => "滑块",
        "spinner" => "微调框",
        "status bar" => "状态栏",
        "tab" => "选项卡",
        "tab item" => "选项卡项目",
        "text" => "文本",
        "toolbar" => "工具栏",
        "tooltip" => "工具提示",
        "tree" => "树",
        "tree item" => "树项目",
        "custom" => "自定义",
        "group" => "组",
        "thumb" => "滑块柄",
        "data grid" => "数据网格",
        "data item" => "数据项",
        "document" => "document",
        "split button" => "拆分按钮",
        "window" => "窗口",
        "pane" => "窗格",
        "header" => "标题",
        "header item" => "标题项",
        "table" => "表格",
        "title bar" => "标题栏",
        "separator" => "分隔符",
        "semantic zoom" => "语义缩放",
        "app bar" => "应用栏",
        _ => "元素",
    }
}

/// Find byte/UTF-16 slice offset inside `haystack` honoring optional `prefix` and `suffix`.
pub fn locate_text_span_utf16(
    haystack: &str,
    needle: &str,
    prefix: Option<&str>,
    suffix: Option<&str>,
) -> Result<(usize, usize), String> {
    if needle.is_empty() {
        return Err("selectText target text must be non-empty".to_string());
    }
    let full_pattern = format!(
        "{}{}{}",
        prefix.unwrap_or(""),
        needle,
        suffix.unwrap_or("")
    );
    let byte_pos = haystack
        .find(&full_pattern)
        .ok_or_else(|| format!("text {:?} not found in element content", full_pattern))?;
    let needle_byte_start = byte_pos + prefix.unwrap_or("").len();
    let needle_byte_end = needle_byte_start + needle.len();
    let utf16_start = haystack[..needle_byte_start].encode_utf16().count();
    let utf16_end = haystack[..needle_byte_end].encode_utf16().count();
    Ok((utf16_start, utf16_end))
}

#[cfg(windows)]
pub mod win {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use windows_sys::Win32::Foundation::{SysAllocString, SysFreeString, SysStringLen, HWND};
    use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED, SAFEARRAY};
    use windows_sys::Win32::System::Ole::{
        SafeArrayDestroy, SafeArrayGetDim, SafeArrayGetElement, SafeArrayGetLBound,
        SafeArrayGetUBound,
    };
    use windows_sys::Win32::System::Variant::{
        VariantClear, VARIANT, VT_ARRAY, VT_BOOL, VT_BSTR, VT_I4, VT_R8,
    };
    use windows_sys::Win32::UI::Accessibility::{
        AutomationElementMode_Full, ConditionType_True, ExpandCollapsePattern_Collapse,
        ExpandCollapsePattern_Expand, InvokePattern_Invoke,
        LegacyIAccessiblePattern_DoDefaultAction, LegacyIAccessiblePattern_SetValue,
        NavigateDirection, NavigateDirection_FirstChild, NavigateDirection_NextSibling,
        ScrollItemPattern_ScrollIntoView, SelectionItemPattern_AddToSelection,
        SelectionItemPattern_RemoveFromSelection, SelectionItemPattern_Select,
        TextPatternRangeEndpoint_End, TextPatternRangeEndpoint_Start,
        TextPattern_get_DocumentRange, TextRange_FindText, TextRange_GetText, TextRange_MoveEndpointByRange,
        TextRange_Select, TogglePattern_Toggle, TreeScope_Element, UiaCacheRequest, UiaCondition,
        UiaGetPatternProvider, UiaGetPropertyValue, UiaHUiaNodeFromVariant, UiaNavigate,
        UiaNodeFromHandle, UiaNodeRelease, UiaPatternRelease, UiaSetFocus, UiaTextRangeRelease,
        ValuePattern_SetValue, HUIANODE, HUIAPATTERNOBJECT, HUIATEXTRANGE,
        UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId,
        UIA_ExpandCollapsePatternId, UIA_InvokePatternId, UIA_LegacyIAccessiblePatternId,
        UIA_NamePropertyId, UIA_SelectionItemPatternId, UIA_TextPatternId, UIA_TogglePatternId,
        UIA_ValuePatternId, UIA_ValueValuePropertyId,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;

    const UIA_LOCALIZED_CONTROL_TYPE_PROP: i32 = 30004;
    const UIA_AUTOMATION_ID_PROP: i32 = 30011;
    const UIA_HAS_KEYBOARD_FOCUS_PROP: i32 = 30008;
    const UIA_IS_ENABLED_PROP: i32 = 30010;
    const UIA_IS_OFFSCREEN_PROP: i32 = 30022;
    const UIA_NATIVE_WINDOW_HANDLE_PROP: i32 = 30020;
    const UIA_SCROLL_ITEM_PATTERN_ID: i32 = 10017;

    const WM_GETTEXTLENGTH: u32 = 0x000E;
    const WM_GETTEXT: u32 = 0x000D;
    const EM_SETSEL: u32 = 0x00B1;

    fn ensure_com() {
        unsafe {
            let _ = CoInitializeEx(ptr::null(), COINIT_MULTITHREADED as u32);
        }
    }

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    struct NodeGuard(HUIANODE);
    impl Drop for NodeGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = UiaNodeRelease(self.0);
                }
            }
        }
    }

    struct PatternGuard(HUIAPATTERNOBJECT);
    impl Drop for PatternGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = UiaPatternRelease(self.0);
                }
            }
        }
    }

    struct TextRangeGuard(HUIATEXTRANGE);
    impl Drop for TextRangeGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = UiaTextRangeRelease(self.0);
                }
            }
        }
    }

    unsafe fn has_pattern(node: HUIANODE, pattern_id: i32) -> bool {
        let mut hpat: HUIAPATTERNOBJECT = ptr::null_mut();
        if UiaGetPatternProvider(node, pattern_id, &mut hpat) >= 0 && !hpat.is_null() {
            let _g = PatternGuard(hpat);
            true
        } else {
            false
        }
    }

    unsafe fn probe_exposed_actions(node: HUIANODE) -> Vec<String> {
        let mut actions = Vec::new();
        if has_pattern(node, UIA_InvokePatternId) { actions.push("Invoke".to_string()); }
        if has_pattern(node, UIA_TogglePatternId) { actions.push("Toggle".to_string()); }
        if has_pattern(node, UIA_ExpandCollapsePatternId) {
            actions.push("Expand".to_string());
            actions.push("Collapse".to_string());
        }
        if has_pattern(node, UIA_SelectionItemPatternId) {
            actions.push("Select".to_string());
            actions.push("AddToSelection".to_string());
            actions.push("RemoveFromSelection".to_string());
        }
        if has_pattern(node, UIA_SCROLL_ITEM_PATTERN_ID) { actions.push("ScrollIntoView".to_string()); }
        if has_pattern(node, UIA_LegacyIAccessiblePatternId) {
            if let Some(def_s) = prop_string(node, 30096) {
                if !def_s.trim().is_empty() { actions.push("DefaultAction".to_string()); }
            }
        }
        actions
    }

    unsafe fn bstr_to_string(bstr: windows_sys::core::BSTR) -> String {
        if bstr.is_null() {
            return String::new();
        }
        let len = SysStringLen(bstr) as usize;
        let slice = std::slice::from_raw_parts(bstr, len);
        String::from_utf16_lossy(slice)
    }

    unsafe fn prop_string(hnode: HUIANODE, prop_id: i32) -> Option<String> {
        let mut var: VARIANT = std::mem::zeroed();
        if UiaGetPropertyValue(hnode, prop_id, &mut var) < 0 {
            return None;
        }
        let vt = var.Anonymous.Anonymous.vt;
        let out = if vt == VT_BSTR {
            let s = bstr_to_string(var.Anonymous.Anonymous.Anonymous.bstrVal);
            if s.is_empty() { None } else { Some(s) }
        } else {
            None
        };
        let _ = VariantClear(&mut var);
        out
    }

    unsafe fn prop_i32(hnode: HUIANODE, prop_id: i32) -> Option<i32> {
        let mut var: VARIANT = std::mem::zeroed();
        if UiaGetPropertyValue(hnode, prop_id, &mut var) < 0 {
            return None;
        }
        let vt = var.Anonymous.Anonymous.vt;
        let out = if vt == VT_I4 {
            Some(var.Anonymous.Anonymous.Anonymous.lVal)
        } else {
            None
        };
        let _ = VariantClear(&mut var);
        out
    }

    unsafe fn prop_bool(hnode: HUIANODE, prop_id: i32, default: bool) -> bool {
        let mut var: VARIANT = std::mem::zeroed();
        if UiaGetPropertyValue(hnode, prop_id, &mut var) < 0 {
            return default;
        }
        let vt = var.Anonymous.Anonymous.vt;
        let out = if vt == VT_BOOL {
            var.Anonymous.Anonymous.Anonymous.boolVal != 0
        } else {
            default
        };
        let _ = VariantClear(&mut var);
        out
    }

    unsafe fn prop_rect(hnode: HUIANODE) -> Option<(i32, i32, i32, i32)> {
        let mut var: VARIANT = std::mem::zeroed();
        if UiaGetPropertyValue(hnode, UIA_BoundingRectanglePropertyId, &mut var) < 0 {
            return None;
        }
        let vt = var.Anonymous.Anonymous.vt;
        let mut res = None;
        if vt == (VT_ARRAY | VT_R8) {
            let psa = var.Anonymous.Anonymous.Anonymous.parray;
            if !psa.is_null() {
                let mut lb = 0i32;
                let mut ub = -1i32;
                if SafeArrayGetLBound(psa, 1, &mut lb) >= 0
                    && SafeArrayGetUBound(psa, 1, &mut ub) >= 0
                    && (ub - lb + 1) >= 4
                {
                    let mut vals = [0.0f64; 4];
                    let mut ok = true;
                    for k in 0..4 {
                        let idx = lb + k;
                        if SafeArrayGetElement(psa, &idx, (&mut vals[k as usize] as *mut f64).cast())
                            < 0
                        {
                            ok = false;
                            break;
                        }
                    }
                    if ok && vals[2].is_finite() && vals[3].is_finite() {
                        res = Some((
                            vals[0].round() as i32,
                            vals[1].round() as i32,
                            vals[2].round() as i32,
                            vals[3].round() as i32,
                        ));
                    }
                }
            }
        }
        let _ = VariantClear(&mut var);
        res
    }

    unsafe fn read_text_pattern_or_hwnd_text(node: HUIANODE) -> Option<String> {
        let mut hpat: HUIAPATTERNOBJECT = ptr::null_mut();
        if UiaGetPatternProvider(node, UIA_TextPatternId, &mut hpat) >= 0 && !hpat.is_null() {
            let pat = PatternGuard(hpat);
            let mut doc_range: HUIATEXTRANGE = ptr::null_mut();
            if TextPattern_get_DocumentRange(pat.0, &mut doc_range) >= 0 && !doc_range.is_null() {
                let doc = TextRangeGuard(doc_range);
                let mut bstr: windows_sys::core::BSTR = ptr::null();
                if TextRange_GetText(doc.0, 1024, &mut bstr) >= 0 && !bstr.is_null() {
                    let s = bstr_to_string(bstr);
                    SysFreeString(bstr);
                    let clean = s.trim_matches('\0').trim_end_matches(['\r', '\n']).to_string();
                    if !clean.is_empty() {
                        return Some(clean);
                    }
                }
            }
        }
        if let Some(child_hwnd_i32) = prop_i32(node, UIA_NATIVE_WINDOW_HANDLE_PROP) {
            if child_hwnd_i32 != 0 {
                let chwnd = child_hwnd_i32 as isize as HWND;
                let len = SendMessageW(chwnd, WM_GETTEXTLENGTH, 0, 0);
                if len > 0 && len < 65536 {
                    let mut buf = vec![0u16; (len as usize) + 2];
                    let got = SendMessageW(chwnd, WM_GETTEXT, buf.len(), buf.as_mut_ptr() as isize);
                    if got > 0 {
                        let s = String::from_utf16_lossy(&buf[..got as usize])
                            .trim_matches('\0')
                            .trim_end_matches(['\r', '\n'])
                            .to_string();
                        if !s.is_empty() {
                            return Some(s);
                        }
                    }
                }
            }
        }
        None
    }

    unsafe fn navigate_node(hnode: HUIANODE, dir: NavigateDirection) -> Option<NodeGuard> {
        let mut cond = UiaCondition {
            ConditionType: ConditionType_True,
        };
        let mut req = UiaCacheRequest {
            pViewCondition: &mut cond,
            Scope: TreeScope_Element,
            pProperties: ptr::null_mut(),
            cProperties: 0,
            pPatterns: ptr::null_mut(),
            cPatterns: 0,
            automationElementMode: AutomationElementMode_Full,
        };
        let mut psa: *mut SAFEARRAY = ptr::null_mut();
        let mut tree_bstr: windows_sys::core::BSTR = ptr::null();
        let hr = UiaNavigate(hnode, dir, &mut cond, &mut req, &mut psa, &mut tree_bstr);
        if !tree_bstr.is_null() {
            SysFreeString(tree_bstr);
        }
        if hr < 0 || psa.is_null() {
            if !psa.is_null() {
                let _ = SafeArrayDestroy(psa);
            }
            return None;
        }

        let dims = SafeArrayGetDim(psa);
        let mut elem_var: VARIANT = std::mem::zeroed();
        let got = if dims == 2 {
            let mut lb1 = 0i32;
            let mut lb2 = 0i32;
            let _ = SafeArrayGetLBound(psa, 1, &mut lb1);
            let _ = SafeArrayGetLBound(psa, 2, &mut lb2);
            let indices = [lb1, lb2];
            SafeArrayGetElement(psa, indices.as_ptr(), (&mut elem_var as *mut VARIANT).cast()) >= 0
        } else if dims == 1 {
            let mut lb1 = 0i32;
            let _ = SafeArrayGetLBound(psa, 1, &mut lb1);
            SafeArrayGetElement(psa, &lb1, (&mut elem_var as *mut VARIANT).cast()) >= 0
        } else {
            false
        };
        let _ = SafeArrayDestroy(psa);
        if !got {
            return None;
        }

        let mut child_node: HUIANODE = ptr::null_mut();
        let hr_node = UiaHUiaNodeFromVariant(&mut elem_var, &mut child_node);
        let _ = VariantClear(&mut elem_var);
        if hr_node >= 0 && !child_node.is_null() {
            Some(NodeGuard(child_node))
        } else {
            None
        }
    }

    fn walk_uia_subtree(
        node: HUIANODE,
        depth: usize,
        nav_path: &[usize],
        max_depth: usize,
        max_elements: usize,
        out: &mut Vec<AxElement>,
    ) {
        if out.len() >= max_elements || depth > max_depth {
            return;
        }
        if depth > 0 {
            unsafe {
                let offscreen = prop_bool(node, UIA_IS_OFFSCREEN_PROP, false);
                if let Some((x, y, w, h)) = prop_rect(node) {
                    if !offscreen && w > 0 && h > 0 {
                        let ctrl_id = prop_i32(node, UIA_ControlTypePropertyId).unwrap_or(0);
                        let (role_en, zh_default) = control_type_info(ctrl_id);
                        let localized_role = prop_string(node, UIA_LOCALIZED_CONTROL_TYPE_PROP)
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(role_en))
                            .unwrap_or_else(|| zh_default.to_string());
                        let role = role_en.to_string();
                        let name = prop_string(node, UIA_NamePropertyId).unwrap_or_default();
                        let mut value = prop_string(node, UIA_ValueValuePropertyId);
                        if value.is_none() && matches!(ctrl_id, 50004 | 50030) {
                            value = read_text_pattern_or_hwnd_text(node);
                        }
                        let automation_id = prop_string(node, UIA_AUTOMATION_ID_PROP);
                        let enabled = prop_bool(node, UIA_IS_ENABLED_PROP, true);
                        let focused = prop_bool(node, UIA_HAS_KEYBOARD_FOCUS_PROP, false);
                        let exposed_actions = probe_exposed_actions(node);

                        let is_interactive = !exposed_actions.is_empty()
                            || matches!(
                                ctrl_id,
                                50000 | 50002 | 50003 | 50004 | 50005 | 50007 | 50011 | 50013
                                    | 50015 | 50016 | 50019 | 50024 | 50029 | 50030 | 50031
                            );
                        if is_interactive || !name.is_empty() || value.is_some() {
                            let idx = (out.len() + 1) as u32;
                            out.push(AxElement {
                                index: idx,
                                role,
                                localized_role,
                                name,
                                value,
                                automation_id,
                                x,
                                y,
                                width: w,
                                height: h,
                                enabled,
                                focused,
                                depth,
                                nav_path: nav_path.to_vec(),
                                exposed_actions,
                            });
                        }
                    }
                }
            }
        }

        if depth == max_depth || out.len() >= max_elements {
            return;
        }

        let mut child_opt = unsafe { navigate_node(node, NavigateDirection_FirstChild) };
        let mut child_idx = 0usize;
        while let Some(child) = child_opt {
            if out.len() >= max_elements {
                break;
            }
            let mut next_path = nav_path.to_vec();
            next_path.push(child_idx);
            walk_uia_subtree(
                child.0,
                depth + 1,
                &next_path,
                max_depth,
                max_elements,
                out,
            );
            child_opt = unsafe { navigate_node(child.0, NavigateDirection_NextSibling) };
            child_idx += 1;
        }
    }

    pub fn collect_window_ax_elements(hwnd: isize) -> Result<Vec<AxElement>, String> {
        ensure_com();
        let mut root: HUIANODE = ptr::null_mut();
        let hr = unsafe { UiaNodeFromHandle(hwnd as HWND, &mut root) };
        if hr < 0 || root.is_null() {
            return Err(format!("UiaNodeFromHandle(hwnd={}) failed: hr=0x{:08X}", hwnd, hr as u32));
        }
        let root_guard = NodeGuard(root);
        let mut elements = Vec::new();
        walk_uia_subtree(root_guard.0, 0, &[], MAX_UIA_TREE_DEPTH, MAX_UIA_TREE_ELEMENTS, &mut elements);
        Ok(elements)
    }

    fn resolve_live_node(hwnd: isize, nav_path: &[usize]) -> Result<NodeGuard, String> {
        ensure_com();
        let mut root: HUIANODE = ptr::null_mut();
        let hr = unsafe { UiaNodeFromHandle(hwnd as HWND, &mut root) };
        if hr < 0 || root.is_null() {
            return Err(format!("UiaNodeFromHandle({}) failed: 0x{:08X}", hwnd, hr as u32));
        }
        let mut current = NodeGuard(root);
        for &step in nav_path {
            let mut child = unsafe { navigate_node(current.0, NavigateDirection_FirstChild) }
                .ok_or_else(|| "UIA element path changed (first child missing)".to_string())?;
            for _ in 0..step {
                child = unsafe { navigate_node(child.0, NavigateDirection_NextSibling) }
                    .ok_or_else(|| "UIA element path changed (sibling missing)".to_string())?;
            }
            current = child;
        }
        Ok(current)
    }

    pub fn try_uia_invoke(hwnd: isize, el: &AxElement) -> bool {
        let Ok(node) = resolve_live_node(hwnd, &el.nav_path) else {
            return false;
        };
        unsafe {
            let _ = UiaSetFocus(node.0);
            let mut hpat: HUIAPATTERNOBJECT = ptr::null_mut();
            if UiaGetPatternProvider(node.0, UIA_InvokePatternId, &mut hpat) >= 0 && !hpat.is_null() {
                let g = PatternGuard(hpat);
                if InvokePattern_Invoke(g.0) >= 0 {
                    return true;
                }
            }
            let mut hsel: HUIAPATTERNOBJECT = ptr::null_mut();
            if UiaGetPatternProvider(node.0, UIA_SelectionItemPatternId, &mut hsel) >= 0 && !hsel.is_null() {
                let g = PatternGuard(hsel);
                if SelectionItemPattern_Select(g.0) >= 0 {
                    return true;
                }
            }
            let mut htog: HUIAPATTERNOBJECT = ptr::null_mut();
            if UiaGetPatternProvider(node.0, UIA_TogglePatternId, &mut htog) >= 0 && !htog.is_null() {
                let g = PatternGuard(htog);
                if TogglePattern_Toggle(g.0) >= 0 {
                    return true;
                }
            }
        }
        false
    }

    pub fn try_uia_set_value(hwnd: isize, el: &AxElement, value: &str) -> bool {
        let Ok(node) = resolve_live_node(hwnd, &el.nav_path) else {
            return false;
        };
        let val_w = to_wide(value);
        unsafe {
            let _ = UiaSetFocus(node.0);
            let mut hpat: HUIAPATTERNOBJECT = ptr::null_mut();
            if UiaGetPatternProvider(node.0, UIA_ValuePatternId, &mut hpat) >= 0 && !hpat.is_null() {
                let g = PatternGuard(hpat);
                if ValuePattern_SetValue(g.0, val_w.as_ptr()) >= 0 {
                    return true;
                }
            }
            let mut hleg: HUIAPATTERNOBJECT = ptr::null_mut();
            if UiaGetPatternProvider(node.0, UIA_LegacyIAccessiblePatternId, &mut hleg) >= 0
                && !hleg.is_null()
            {
                let g = PatternGuard(hleg);
                if LegacyIAccessiblePattern_SetValue(g.0, val_w.as_ptr()) >= 0 {
                    return true;
                }
            }
        }
        false
    }

    #[allow(dead_code)]
    pub fn uia_select_text(
        hwnd: isize,
        el: &AxElement,
        target_text: &str,
        prefix: Option<&str>,
        suffix: Option<&str>,
        selection_type: &str,
    ) -> Result<(), String> {
        let node = resolve_live_node(hwnd, &el.nav_path)?;
        unsafe {
            let _ = UiaSetFocus(node.0);

            // 1. Try UIAutomation TextPattern first
            let mut hpat: HUIAPATTERNOBJECT = ptr::null_mut();
            if UiaGetPatternProvider(node.0, UIA_TextPatternId, &mut hpat) >= 0 && !hpat.is_null() {
                let pat = PatternGuard(hpat);
                let mut doc_range: HUIATEXTRANGE = ptr::null_mut();
                if TextPattern_get_DocumentRange(pat.0, &mut doc_range) >= 0 && !doc_range.is_null() {
                    let doc = TextRangeGuard(doc_range);
                    let full_query = format!(
                        "{}{}{}",
                        prefix.unwrap_or(""),
                        target_text,
                        suffix.unwrap_or("")
                    );
                    let q_w = to_wide(&full_query);
                    let bstr_full = SysAllocString(q_w.as_ptr());
                    let mut outer_found: HUIATEXTRANGE = ptr::null_mut();
                    let hr_find = TextRange_FindText(doc.0, bstr_full, 0, 0, &mut outer_found);
                    SysFreeString(bstr_full);

                    if hr_find >= 0 && !outer_found.is_null() {
                        let outer = TextRangeGuard(outer_found);
                        let target_range = if prefix.is_some() || suffix.is_some() {
                            let t_w = to_wide(target_text);
                            let bstr_t = SysAllocString(t_w.as_ptr());
                            let mut inner_found: HUIATEXTRANGE = ptr::null_mut();
                            let hr_in = TextRange_FindText(outer.0, bstr_t, 0, 0, &mut inner_found);
                            SysFreeString(bstr_t);
                            if hr_in >= 0 && !inner_found.is_null() {
                                TextRangeGuard(inner_found)
                            } else {
                                outer
                            }
                        } else {
                            outer
                        };

                        match selection_type {
                            "cursor_before" => {
                                let _ = TextRange_MoveEndpointByRange(
                                    target_range.0,
                                    TextPatternRangeEndpoint_End,
                                    target_range.0,
                                    TextPatternRangeEndpoint_Start,
                                );
                            }
                            "cursor_after" => {
                                let _ = TextRange_MoveEndpointByRange(
                                    target_range.0,
                                    TextPatternRangeEndpoint_Start,
                                    target_range.0,
                                    TextPatternRangeEndpoint_End,
                                );
                            }
                            _ => {}
                        }
                        if TextRange_Select(target_range.0) >= 0 {
                            return Ok(());
                        }
                    }
                }
            }

            // 2. Fallback for standard Win32 Edit/RichEdit controls with a native HWND
            if let Some(child_hwnd_i32) = prop_i32(node.0, UIA_NATIVE_WINDOW_HANDLE_PROP) {
                if child_hwnd_i32 != 0 {
                    let chwnd = child_hwnd_i32 as isize as HWND;
                    let len = SendMessageW(chwnd, WM_GETTEXTLENGTH, 0, 0) as usize;
                    let mut buf = vec![0u16; len + 2];
                    let got = SendMessageW(chwnd, WM_GETTEXT, buf.len(), buf.as_mut_ptr() as isize);
                    if got >= 0 {
                        let content = String::from_utf16_lossy(&buf[..got as usize]);
                        let (u16_start, u16_end) =
                            locate_text_span_utf16(&content, target_text, prefix, suffix)?;
                        let (sel_start, sel_end) = match selection_type {
                            "cursor_before" => (u16_start, u16_start),
                            "cursor_after" => (u16_end, u16_end),
                            _ => (u16_start, u16_end),
                        };
                        let _ = SetFocus(chwnd);
                        SendMessageW(chwnd, EM_SETSEL, sel_start, sel_end as isize);
                        return Ok(());
                    }
                }
            }
        }
        Err("element does not support UIA TextPattern or Win32 EM_SETSEL".to_string())
    }

    pub fn uia_secondary_action(
        hwnd: isize,
        el: &AxElement,
        action: &str,
    ) -> Result<bool, String> {
        let canonical = validate_exposed_secondary_action(el, action)?;
        let node = resolve_live_node(hwnd, &el.nav_path)?;
        let act = canonical.to_ascii_lowercase();
        unsafe {
            match act.as_str() {
                "invoke" | "press" => {
                    let mut hpat: HUIAPATTERNOBJECT = ptr::null_mut();
                    if UiaGetPatternProvider(node.0, UIA_InvokePatternId, &mut hpat) >= 0 && !hpat.is_null() {
                        let g = PatternGuard(hpat);
                        return Ok(InvokePattern_Invoke(g.0) >= 0);
                    }
                    Err("element does not support InvokePattern".to_string())
                }
                "defaultaction" | "default" | "dodefaultaction" => {
                    let mut hpat: HUIAPATTERNOBJECT = ptr::null_mut();
                    if UiaGetPatternProvider(node.0, UIA_LegacyIAccessiblePatternId, &mut hpat) >= 0
                        && !hpat.is_null()
                    {
                        let g = PatternGuard(hpat);
                        return Ok(LegacyIAccessiblePattern_DoDefaultAction(g.0) >= 0);
                    }
                    Err("element does not support LegacyIAccessiblePattern".to_string())
                }
                "toggle" => {
                    let mut hpat: HUIAPATTERNOBJECT = ptr::null_mut();
                    if UiaGetPatternProvider(node.0, UIA_TogglePatternId, &mut hpat) >= 0 && !hpat.is_null() {
                        let g = PatternGuard(hpat);
                        return Ok(TogglePattern_Toggle(g.0) >= 0);
                    }
                    Err("element does not support TogglePattern".to_string())
                }
                "expand" => {
                    let mut hpat: HUIAPATTERNOBJECT = ptr::null_mut();
                    if UiaGetPatternProvider(node.0, UIA_ExpandCollapsePatternId, &mut hpat) >= 0
                        && !hpat.is_null()
                    {
                        let g = PatternGuard(hpat);
                        return Ok(ExpandCollapsePattern_Expand(g.0) >= 0);
                    }
                    Err("element does not support ExpandCollapsePattern".to_string())
                }
                "collapse" => {
                    let mut hpat: HUIAPATTERNOBJECT = ptr::null_mut();
                    if UiaGetPatternProvider(node.0, UIA_ExpandCollapsePatternId, &mut hpat) >= 0
                        && !hpat.is_null()
                    {
                        let g = PatternGuard(hpat);
                        return Ok(ExpandCollapsePattern_Collapse(g.0) >= 0);
                    }
                    Err("element does not support ExpandCollapsePattern".to_string())
                }
                "select" => {
                    let mut hpat: HUIAPATTERNOBJECT = ptr::null_mut();
                    if UiaGetPatternProvider(node.0, UIA_SelectionItemPatternId, &mut hpat) >= 0
                        && !hpat.is_null()
                    {
                        let g = PatternGuard(hpat);
                        return Ok(SelectionItemPattern_Select(g.0) >= 0);
                    }
                    Err("element does not support SelectionItemPattern".to_string())
                }
                "add_to_selection" | "addtoselection" => {
                    let mut hpat: HUIAPATTERNOBJECT = ptr::null_mut();
                    if UiaGetPatternProvider(node.0, UIA_SelectionItemPatternId, &mut hpat) >= 0
                        && !hpat.is_null()
                    {
                        let g = PatternGuard(hpat);
                        return Ok(SelectionItemPattern_AddToSelection(g.0) >= 0);
                    }
                    Err("element does not support SelectionItemPattern".to_string())
                }
                "remove_from_selection" | "removefromselection" => {
                    let mut hpat: HUIAPATTERNOBJECT = ptr::null_mut();
                    if UiaGetPatternProvider(node.0, UIA_SelectionItemPatternId, &mut hpat) >= 0
                        && !hpat.is_null()
                    {
                        let g = PatternGuard(hpat);
                        return Ok(SelectionItemPattern_RemoveFromSelection(g.0) >= 0);
                    }
                    Err("element does not support SelectionItemPattern".to_string())
                }
                "scroll_into_view" | "scrollintoview" => {
                    let mut hpat: HUIAPATTERNOBJECT = ptr::null_mut();
                    if UiaGetPatternProvider(node.0, UIA_SCROLL_ITEM_PATTERN_ID, &mut hpat) >= 0
                        && !hpat.is_null()
                    {
                        let g = PatternGuard(hpat);
                        return Ok(ScrollItemPattern_ScrollIntoView(g.0) >= 0);
                    }
                    Err("element does not support ScrollItemPattern".to_string())
                }
                "context_menu" | "right_click" => Ok(false), // Signal caller to right-click center
                other => Err(format!("unsupported secondary action '{}'", other)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_multi_region_coord_resolution_and_validation() {
        let single = vec![ScreenshotRegionMeta {
            id: "win-100".to_string(),
            z_index: 0,
            hwnd: 100,
            origin_x: 200,
            origin_y: 100,
            width: 800,
            height: 600,
        }];
        // Single region allows omitting screenshotId
        assert_eq!(
            resolve_region_coord(&single, (0, 0), 40, 20, None).unwrap(),
            (240, 120)
        );
        // Unknown screenshotId is rejected
        assert!(resolve_region_coord(&single, (0, 0), 40, 20, Some("wrong-id")).is_err());

        // Multiple regions REQUIRE screenshotId
        let multi = vec![
            single[0].clone(),
            ScreenshotRegionMeta {
                id: "popup-200".to_string(),
                z_index: 1,
                hwnd: 200,
                origin_x: 350,
                origin_y: 180,
                width: 220,
                height: 300,
            },
        ];
        assert!(resolve_region_coord(&multi, (0, 0), 40, 20, None).is_err());
        assert_eq!(
            resolve_region_coord(&multi, (0, 0), 40, 20, Some("popup-200")).unwrap(),
            (390, 200)
        );
    }

    #[test]
    fn test_ax_diff_and_locate_text_span() {
        let t1 = "Window hwnd=1 \"Demo\"\n  [1] Button \"Save\" (10,20,80x30)\n  [2] Edit \"Name\" value=\"Alice\" (10,60,200x24)\n";
        let t2 = "Window hwnd=1 \"Demo\"\n  [1] Button \"Save\" (10,20,80x30)\n  [2] Edit \"Name\" value=\"Bob\" (10,60,200x24)\n";
        assert!(diff_ax_state(t1, t1).contains("unchanged"));
        let d = diff_ax_state(t1, t2);
        assert!(d.contains("- ") && d.contains("Alice") && d.contains("+ ") && d.contains("Bob"));

        let (s, e) = locate_text_span_utf16("Hello world, hello Rust!", "hello", Some(", "), Some(" Rust")).unwrap();
        assert_eq!((s, e), (13, 18));
    }

    #[test]
    fn test_exposed_secondary_action_validation_and_tree_format() {
        let paint_btn = AxElement {
            index: 37,
            role: "button".to_string(),
            localized_role: "按钮".to_string(),
            name: "文本".to_string(),
            value: None,
            automation_id: Some("TextTool".to_string()),
            x: 330,
            y: 90,
            width: 28,
            height: 28,
            enabled: true,
            focused: false,
            depth: 8,
            nav_path: vec![0, 1, 0, 0, 2],
            exposed_actions: vec!["Invoke".to_string()],
        };
        let el = AxElement {
            index: 38,
            role: "combo box".to_string(),
            localized_role: "组合框".to_string(),
            name: "Font".to_string(),
            value: Some("Consolas".to_string()),
            automation_id: Some("FontCombo".to_string()),
            x: 10,
            y: 20,
            width: 120,
            height: 28,
            enabled: true,
            focused: true,
            depth: 1,
            nav_path: vec![0, 2],
            exposed_actions: vec!["Expand".to_string(), "Collapse".to_string()],
        };
        let tree = format_ax_tree_with_app("无标题 - 画图", "mspaint.exe", 42, &[paint_btn, el.clone()]);
        assert!(tree.lines().any(|l| l.trim_start() == "37 button (按钮) 文本"), "tree={}", tree);
        assert!(tree.contains("Secondary Actions: Expand, Collapse"), "tree={}", tree);
        assert!(tree.contains("Value: Consolas"), "tree={}", tree);
        assert_eq!(validate_exposed_secondary_action(&el, "Expand").unwrap(), "Expand");
        assert_eq!(validate_exposed_secondary_action(&el, "collapse").unwrap(), "Collapse");
        assert!(validate_exposed_secondary_action(&el, "Toggle").is_err());
        assert!(validate_exposed_secondary_action(&el, "GuessedAction").is_err());
        assert_eq!(AxElement::from_json(&el.to_json()).unwrap(), el);
    }
}
