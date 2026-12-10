//! The system tray of the stand: a StatusNotifierWatcher
//! (`org.kde.StatusNotifierWatcher`, the protocol KDE, GNOME's AppIndicator
//! extension, Cinnamon, XFCE and Qt's `QSystemTrayIcon` speak) on the
//! stand's session bus, and what the `tray` step does with an item: read its
//! id, title and tooltip, activate it as a left click does, read its menu
//! (`com.canonical.dbusmenu`) and click an entry.
//!
//! A toolkit puts its icon on the bus only when a watcher with a host is
//! there (Qt asks `IsStatusNotifierHostRegistered` before it creates the
//! icon), so the stand serves one before the window starts
//! (`[stand] tray = true`). The robot is the host: it never draws an icon.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

/// One node of a dbusmenu layout as D-Bus sends it: `(ia{sv}av)`.
type RawNode = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

/// The items registered with the stand's watcher, as the watcher keeps them:
/// `"<bus name><object path>"`.
pub type Registered = Arc<Mutex<Vec<String>>>;

/// The watcher served on the stand's session bus.
pub struct Watcher {
    items: Registered,
}

/// `(bus name, object path)` of an item from what it registered with: a
/// bus name (the path is the standard `/StatusNotifierItem`), an object path
/// (on the caller's own connection, `sender`), or `"<bus name>/<path>"`.
pub fn item_address(registered: &str, sender: &str) -> (String, String) {
    if registered.starts_with('/') {
        return (sender.to_string(), registered.to_string());
    }
    match registered.find('/') {
        Some(i) => (registered[..i].to_string(), registered[i..].to_string()),
        None => (registered.to_string(), "/StatusNotifierItem".to_string()),
    }
}

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    fn register_status_notifier_item(
        &self,
        service: &str,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) {
        let sender = header.sender().map(|s| s.to_string()).unwrap_or_default();
        let (bus, path) = item_address(service, &sender);
        if let Ok(mut items) = self.items.lock() {
            let key = format!("{bus}{path}");
            if !items.contains(&key) {
                items.push(key);
            }
        }
    }

    fn register_status_notifier_host(&self, _service: &str) {}

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        self.items.lock().map(|i| i.clone()).unwrap_or_default()
    }

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn protocol_version(&self) -> i32 {
        0
    }
}

/// Serves the watcher on the session bus at `address`; the connection serves
/// while it is kept. Returns it and the list the items register into.
pub fn serve_watcher(address: &str) -> Result<(zbus::blocking::Connection, Registered), String> {
    let items: Registered = Default::default();
    let conn = zbus::blocking::connection::Builder::address(address)
        .and_then(|b| {
            b.name("org.kde.StatusNotifierWatcher")?
                .serve_at(
                    "/StatusNotifierWatcher",
                    Watcher {
                        items: items.clone(),
                    },
                )?
                .build()
        })
        .map_err(|e| format!("the tray watcher: {e}"))?;
    Ok((conn, items))
}

/// One tray item as the robot reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Item {
    pub bus: String,
    pub path: String,
    pub id: String,
    pub title: String,
    /// The tooltip's title and text, joined.
    pub tooltip: String,
    /// The object path of its menu (`Menu`), if any.
    pub menu: Option<String>,
}

impl Item {
    /// Whether one of `names` is its id, title or tooltip (compared as step
    /// names are, [`crate::scenario::same_name`]) or a part of the tooltip.
    pub fn matches(&self, names: &[String]) -> bool {
        use crate::scenario::same_name;
        names.is_empty()
            || names.iter().any(|n| {
                same_name(&self.id, n)
                    || same_name(&self.title, n)
                    || same_name(&self.tooltip, n)
                    || (!n.trim().is_empty()
                        && self
                            .tooltip
                            .to_lowercase()
                            .contains(&n.trim().to_lowercase()))
            })
    }

    pub fn describe(&self) -> String {
        format!(
            "id \"{}\", title \"{}\", tooltip \"{}\" ({}{})",
            self.id, self.title, self.tooltip, self.bus, self.path
        )
    }
}

const ITEM_IFACE: &str = "org.kde.StatusNotifierItem";
const MENU_IFACE: &str = "com.canonical.dbusmenu";

fn get_prop(
    conn: &zbus::blocking::Connection,
    bus: &str,
    path: &str,
    iface: &str,
    name: &str,
) -> Option<OwnedValue> {
    let msg = conn
        .call_method(
            Some(bus),
            path,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(iface, name),
        )
        .ok()?;
    let body = msg.body();
    #[allow(clippy::let_and_return)]
    let out = body.deserialize::<OwnedValue>().ok();
    out
}

fn string_of(v: Option<OwnedValue>) -> String {
    v.and_then(|v| String::try_from(v).ok()).unwrap_or_default()
}

/// Reads the item registered as `key` (`"<bus><path>"`).
pub fn read_item(conn: &zbus::blocking::Connection, key: &str) -> Item {
    let (bus, path) = item_address(key, "");
    let prop = |n: &str| get_prop(conn, &bus, &path, ITEM_IFACE, n);
    let tooltip = prop("ToolTip")
        .and_then(|v| <(String, Vec<OwnedValue>, String, String)>::try_from(v).ok())
        .map(|(_, _, title, text)| {
            [title, text]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" — ")
        })
        .unwrap_or_default();
    let menu = prop("Menu")
        .and_then(|v| OwnedObjectPath::try_from(v).ok())
        .map(|p| p.to_string())
        .filter(|p| p != "/");
    Item {
        id: string_of(prop("Id")),
        title: string_of(prop("Title")),
        tooltip,
        menu,
        bus,
        path,
    }
}

/// `Activate` (a left click), `SecondaryActivate` (a middle click) or
/// `ContextMenu` at a point of the screen.
pub fn poke(
    conn: &zbus::blocking::Connection,
    item: &Item,
    method: &str,
    at: (i32, i32),
) -> Result<(), String> {
    conn.call_method(
        Some(item.bus.as_str()),
        item.path.as_str(),
        Some(ITEM_IFACE),
        method,
        &(at.0, at.1),
    )
    .map(|_| ())
    .map_err(|e| format!("{method}: {e}"))
}

/// One entry of a tray menu.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuEntry {
    pub id: i32,
    /// The label without its mnemonic marks (`_`).
    pub label: String,
    pub enabled: bool,
    pub visible: bool,
    pub separator: bool,
    /// `toggle-state`: 1 checked, 0 not, -1 neither.
    pub toggle: i32,
    pub children: Vec<MenuEntry>,
}

/// A dbusmenu label as a person reads it: `_` marks the mnemonic, `__` is
/// an underscore.
pub fn plain_label(label: &str) -> String {
    let mut out = String::new();
    let mut chars = label.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '_' {
            if chars.peek() == Some(&'_') {
                chars.next();
                out.push('_');
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// One node of `GetLayout`'s answer, `(ia{sv}av)`.
pub fn parse_layout(v: Value<'_>) -> Result<MenuEntry, String> {
    let (id, props, children) = RawNode::try_from(v).map_err(|e| format!("a menu entry: {e}"))?;
    let get_bool = |k: &str, default: bool| {
        props
            .get(k)
            .and_then(|v| bool::try_from(v).ok())
            .unwrap_or(default)
    };
    let label = props
        .get("label")
        .and_then(|v| <&str>::try_from(v).ok())
        .map(plain_label)
        .unwrap_or_default();
    let separator = props
        .get("type")
        .and_then(|v| <&str>::try_from(v).ok())
        .is_some_and(|t| t == "separator");
    let toggle = props
        .get("toggle-state")
        .and_then(|v| i32::try_from(v).ok())
        .unwrap_or(-1);
    let mut kids = Vec::new();
    for c in children {
        let inner = Value::from(c);
        // A child is a variant holding the structure.
        let inner = match inner {
            Value::Value(b) => *b,
            other => other,
        };
        kids.push(parse_layout(inner)?);
    }
    Ok(MenuEntry {
        id,
        label,
        enabled: get_bool("enabled", true),
        visible: get_bool("visible", true),
        separator,
        toggle,
        children: kids,
    })
}

/// The whole menu of `item` (its root's children), asked to update first
/// (`AboutToShow`: Qt builds a menu just before it is shown).
pub fn read_menu(conn: &zbus::blocking::Connection, item: &Item) -> Result<Vec<MenuEntry>, String> {
    let path = item.menu.as_deref().ok_or("the item has no menu")?;
    let _ = conn.call_method(
        Some(item.bus.as_str()),
        path,
        Some(MENU_IFACE),
        "AboutToShow",
        &(0i32,),
    );
    let msg = conn
        .call_method(
            Some(item.bus.as_str()),
            path,
            Some(MENU_IFACE),
            "GetLayout",
            &(0i32, -1i32, Vec::<String>::new()),
        )
        .map_err(|e| format!("GetLayout: {e}"))?;
    let body = msg.body();
    let (_revision, root): (u32, RawNode) =
        body.deserialize().map_err(|e| format!("GetLayout: {e}"))?;
    let mut out = Vec::new();
    for c in root.2 {
        let v = match Value::from(c) {
            Value::Value(b) => *b,
            other => other,
        };
        out.push(parse_layout(v)?);
    }
    Ok(out)
}

/// Opens a submenu before its entries are read (`AboutToShow` of its id).
pub fn about_to_show(conn: &zbus::blocking::Connection, item: &Item, id: i32) {
    if let Some(path) = item.menu.as_deref() {
        let _ = conn.call_method(
            Some(item.bus.as_str()),
            path,
            Some(MENU_IFACE),
            "AboutToShow",
            &(id,),
        );
    }
}

/// Clicks the entry `id` of the item's menu (`Event "clicked"`).
pub fn click(conn: &zbus::blocking::Connection, item: &Item, id: i32) -> Result<(), String> {
    let path = item.menu.as_deref().ok_or("the item has no menu")?;
    conn.call_method(
        Some(item.bus.as_str()),
        path,
        Some(MENU_IFACE),
        "Event",
        &(id, "clicked", Value::from(0i32), 0u32),
    )
    .map(|_| ())
    .map_err(|e| format!("Event clicked: {e}"))
}

/// The entry at `path` (labels from the top: a submenu, then its entry),
/// visible ones only, compared as step names are.
pub fn find_entry<'a>(entries: &'a [MenuEntry], path: &[String]) -> Option<&'a MenuEntry> {
    let (first, rest) = path.split_first()?;
    let e = entries
        .iter()
        .find(|e| e.visible && !e.separator && crate::scenario::same_name(&e.label, first))?;
    if rest.is_empty() {
        Some(e)
    } else {
        find_entry(&e.children, rest)
    }
}

/// The menu as indented lines (for the report and `NN-<step>-tray.txt`).
pub fn describe_menu(entries: &[MenuEntry]) -> String {
    fn walk(out: &mut String, es: &[MenuEntry], depth: usize) {
        for e in es {
            if !e.visible {
                continue;
            }
            let pad = "  ".repeat(depth);
            if e.separator {
                out.push_str(&format!("{pad}——\n"));
                continue;
            }
            let mark = match e.toggle {
                1 => "[x] ",
                0 => "[ ] ",
                _ => "",
            };
            out.push_str(&format!(
                "{pad}{mark}{}{}\n",
                e.label,
                if e.enabled { "" } else { " (disabled)" }
            ));
            walk(out, &e.children, depth + 1);
        }
    }
    let mut out = String::new();
    walk(&mut out, entries, 0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::StructureBuilder;

    #[test]
    fn an_item_is_addressed_by_name_path_or_both() {
        assert_eq!(
            item_address("org.kde.StatusNotifierItem-12-1", ":1.5"),
            (
                "org.kde.StatusNotifierItem-12-1".into(),
                "/StatusNotifierItem".into()
            )
        );
        assert_eq!(
            item_address("/org/ayatana/NotificationItem/x", ":1.5"),
            (":1.5".into(), "/org/ayatana/NotificationItem/x".into())
        );
        assert_eq!(
            item_address(":1.7/StatusNotifierItem", ":1.5"),
            (":1.7".into(), "/StatusNotifierItem".into())
        );
    }

    #[test]
    fn mnemonics_go_from_labels() {
        assert_eq!(plain_label("_Open Rexon"), "Open Rexon");
        assert_eq!(plain_label("Save__as"), "Save_as");
        assert_eq!(plain_label("Plain"), "Plain");
    }

    fn node(id: i32, label: &str, kids: Vec<Value<'static>>) -> Value<'static> {
        let mut props: HashMap<String, Value<'static>> = HashMap::new();
        props.insert("label".into(), Value::from(label.to_string()));
        if label.is_empty() {
            props.insert("type".into(), Value::from("separator".to_string()));
        }
        if label == "Sound" {
            props.insert("toggle-state".into(), Value::from(1i32));
        }
        if label == "Later" {
            props.insert("enabled".into(), Value::from(false));
        }
        let kids: Vec<Value<'static>> = kids
            .into_iter()
            .map(|k| Value::Value(Box::new(k)))
            .collect();
        StructureBuilder::new()
            .add_field(id)
            .add_field(props)
            .add_field(kids)
            .build()
            .unwrap()
            .into()
    }

    #[test]
    fn a_layout_becomes_a_tree_of_entries() {
        let root = node(
            0,
            "",
            vec![
                node(1, "_Open Rexon", vec![]),
                node(2, "", vec![]),
                node(
                    3,
                    "Sections",
                    vec![node(4, "Steam", vec![]), node(5, "Later", vec![])],
                ),
                node(6, "Sound", vec![]),
            ],
        );
        let tree = parse_layout(root).unwrap();
        let es = &tree.children;
        assert_eq!(es.len(), 4);
        assert_eq!(es[0].label, "Open Rexon");
        assert!(es[1].separator);
        assert_eq!(es[3].toggle, 1);
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(find_entry(es, &s(&["Sections", "Steam"])).unwrap().id, 4);
        assert_eq!(find_entry(es, &s(&["open rexon"])).unwrap().id, 1);
        assert!(find_entry(es, &s(&["Sections", "Nope"])).is_none());
        let text = describe_menu(es);
        assert!(
            text.contains("Open Rexon\n——\nSections\n  Steam\n  Later (disabled)\n[x] Sound\n"),
            "{text}"
        );
    }

    #[test]
    fn an_item_matches_by_id_title_or_tooltip() {
        let it = Item {
            id: "rexon".into(),
            title: "Rexon".into(),
            tooltip: "Rexon — wallpaper paused".into(),
            ..Default::default()
        };
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(it.matches(&s(&["Rexon"])));
        assert!(it.matches(&s(&["wallpaper paused"])));
        assert!(it.matches(&[]));
        assert!(!it.matches(&s(&["Arch-Update"])));
    }
}
