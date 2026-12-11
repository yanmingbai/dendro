// M0 spike: AT-SPI client — enumerate, find, act, type, read back, measure latency.
// Usage:
//   m0-atspi list
//   m0-atspi dump <app-substr> [depth]
//   m0-atspi find <term>
//   m0-atspi extents <term>
//   m0-atspi click <term>
//   m0-atspi type <term> <text>
//   m0-atspi text <term>
//   m0-atspi focus <term>
//   m0-atspi bench <term> <extents|text|click|type> [n] [text]
// Output: JSON lines with latencies in ms.

use std::time::Instant;

use atspi::connection::AccessibilityConnection;
use atspi::proxy::{
    accessible::AccessibleProxy, action::ActionProxy, component::ComponentProxy,
    editable_text::EditableTextProxy, text::TextProxy,
};
use atspi::CoordType;
use atspi::zbus;
use atspi::zbus::proxy::CacheProperties;
use futures_lite::future::block_on;

fn out(v: serde_json::Value) {
    println!("{v}");
}

async fn acc<'a>(
    conn: &'a zbus::Connection,
    dest: &str,
    path: &str,
) -> zbus::Result<AccessibleProxy<'a>> {
    AccessibleProxy::builder(conn)
        .destination(dest.to_string())?
        .path(path.to_string())?
        .cache_properties(CacheProperties::No)
        .build()
        .await
}

struct Node {
    dest: String,
    path: String,
    role: String,
    name: String,
}

fn err(e: impl std::fmt::Display) -> serde_json::Value {
    serde_json::json!({"ok": false, "error": e.to_string()})
}

async fn app_roots(
    conn: &zbus::Connection,
    a11y: &AccessibilityConnection,
) -> Result<Vec<(String, String, String)>, String> {
    let root = a11y.root_accessible_on_registry().await.map_err(|e| e.to_string())?;
    let children = root.get_children().await.map_err(|e| e.to_string())?;
    let mut apps = Vec::new();
    for c in children {
        let Some(dest) = c.name_as_str() else { continue };
        let path = c.path_as_str().to_string();
        let name = match acc(conn, dest, &path).await {
            Ok(p) => p.name().await.unwrap_or_default(),
            Err(_) => String::new(),
        };
        apps.push((dest.to_string(), path, name));
    }
    Ok(apps)
}

async fn walk(
    conn: &zbus::Connection,
    dest: &str,
    path: &str,
    depth: u32,
    max_depth: u32,
    out_nodes: &mut Vec<Node>,
) {
    if out_nodes.len() > 4000 {
        return;
    }
    let Ok(p) = acc(conn, dest, path).await else { return };
    let name = p.name().await.unwrap_or_default();
    let role = p
        .get_role()
        .await
        .map(|r| format!("{r:?}"))
        .unwrap_or_else(|_| "?".into());
    out_nodes.push(Node {
        dest: dest.to_string(),
        path: path.to_string(),
        role,
        name,
    });
    if depth >= max_depth {
        return;
    }
    let Ok(children) = p.get_children().await else { return };
    for c in children {
        let Some(cd) = c.name_as_str() else { continue };
        let cp = c.path_as_str().to_string();
        if cp == "/org/a11y/atspi/null" {
            continue;
        }
        Box::pin(walk(conn, cd, &cp, depth + 1, max_depth, out_nodes)).await;
    }
}

async fn collect_all(conn: &zbus::Connection, a11y: &AccessibilityConnection) -> Vec<Node> {
    let apps = app_roots(conn, a11y).await.unwrap_or_default();
    let filter = std::env::var("DENDRO_A11Y_APP").ok().filter(|s| !s.is_empty());
    let mut nodes = Vec::new();
    for (dest, path, name) in apps {
        if let Some(f) = &filter {
            if !name.to_lowercase().contains(&f.to_lowercase()) {
                continue;
            }
        }
        walk(conn, &dest, &path, 0, 12, &mut nodes).await;
    }
    nodes
}

async fn interfaces(conn: &zbus::Connection, dest: &str, path: &str) -> Option<atspi::InterfaceSet> {
    acc(conn, dest, path).await.ok()?.get_interfaces().await.ok()
}

async fn find_node(
    conn: &zbus::Connection,
    a11y: &AccessibilityConnection,
    term: &str,
    need: atspi::Interface,
) -> Result<Node, String> {
    let term_lc = term.to_lowercase();
    let mut nodes = collect_all(conn, a11y).await;
    // prefer nodes whose name matches; then those with required interface
    nodes.sort_by_key(|n| {
        let name_hit = n.name.to_lowercase().contains(&term_lc);
        let role_hit = n.role.to_lowercase().contains(&term_lc);
        let path_hit = n.path.contains(term);
        (!(name_hit || path_hit || role_hit)) as u8
    });
    for n in nodes {
        let (name_hit, path_hit, role_hit) = (
            n.name.to_lowercase().contains(&term_lc),
            n.path.contains(term),
            n.role.to_lowercase().contains(&term_lc),
        );
        if !(name_hit || path_hit || role_hit) {
            continue;
        }
        if let Some(ifs) = interfaces(conn, &n.dest, &n.path).await {
            if ifs.contains(need) {
                return Ok(n);
            }
        }
    }
    Err(format!("no node matching {term:?} with {need:?}"))
}

async fn cmd_list(conn: &zbus::Connection, a11y: &AccessibilityConnection) {
    match app_roots(conn, a11y).await {
        Ok(apps) => {
            for (dest, path, name) in apps {
                let cc = match acc(conn, &dest, &path).await {
                    Ok(p) => p.child_count().await.ok(),
                    Err(_) => None,
                };
                out(serde_json::json!({"ok": true, "dest": dest, "path": path, "name": name, "child_count": cc}));
            }
        }
        Err(e) => out(err(e)),
    }
}

async fn cmd_dump(
    conn: &zbus::Connection,
    a11y: &AccessibilityConnection,
    term: &str,
    max_depth: u32,
) {
    let term_lc = term.to_lowercase();
    match app_roots(conn, a11y).await {
        Ok(apps) => {
            for (dest, path, name) in apps {
                if !term.is_empty() && !name.to_lowercase().contains(&term_lc) {
                    continue;
                }
                let mut nodes = Vec::new();
                walk(conn, &dest, &path, 0, max_depth, &mut nodes).await;
                out(serde_json::json!({"ok": true, "app": name, "dest": dest, "path": path, "nodes": nodes.len()}));
                for n in nodes {
                    out(serde_json::json!({"ok": true, "role": n.role, "name": n.name, "path": n.path, "dest": n.dest}));
                }
            }
        }
        Err(e) => out(err(e)),
    }
}

async fn cmd_find(conn: &zbus::Connection, a11y: &AccessibilityConnection, term: &str) {
    let term_lc = term.to_lowercase();
    let nodes = collect_all(conn, a11y).await;
    let mut hits = 0;
    for n in nodes {
        if n.name.to_lowercase().contains(&term_lc) || n.role.to_lowercase().contains(&term_lc) {
            hits += 1;
            out(serde_json::json!({"ok": true, "role": n.role, "name": n.name, "path": n.path, "dest": n.dest}));
        }
    }
    out(serde_json::json!({"ok": true, "hits": hits}));
}

async fn cmd_extents(
    conn: &zbus::Connection,
    a11y: &AccessibilityConnection,
    term: &str,
    repeats: u32,
) -> Result<(), String> {
    let n = find_node(conn, a11y, term, atspi::Interface::Component).await?;
    let p = ComponentProxy::builder(conn)
        .destination(n.dest.clone())
        .map_err(|e| e.to_string())?
        .path(n.path.clone())
        .map_err(|e| e.to_string())?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(|e| e.to_string())?;
    let mut lat = Vec::new();
    let mut ext = (0, 0, 0, 0);
    for _ in 0..repeats.max(1) {
        let t = Instant::now();
        ext = p.get_extents(CoordType::Screen).await.map_err(|e| e.to_string())?;
        lat.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    out(serde_json::json!({"ok": true, "op": "extents", "name": n.name, "role": n.role,
        "x": ext.0, "y": ext.1, "w": ext.2, "h": ext.3, "lat_ms": lat}));
    Ok(())
}

async fn cmd_text(
    conn: &zbus::Connection,
    a11y: &AccessibilityConnection,
    term: &str,
    repeats: u32,
) -> Result<(), String> {
    let n = find_node(conn, a11y, term, atspi::Interface::Text).await?;
    let p = TextProxy::builder(conn)
        .destination(n.dest.clone())
        .map_err(|e| e.to_string())?
        .path(n.path.clone())
        .map_err(|e| e.to_string())?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(|e| e.to_string())?;
    let mut lat = Vec::new();
    let mut text = String::new();
    for _ in 0..repeats.max(1) {
        let t = Instant::now();
        text = p.get_text(0, -1).await.map_err(|e| e.to_string())?;
        lat.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    out(serde_json::json!({"ok": true, "op": "text", "name": n.name, "text": text, "lat_ms": lat}));
    Ok(())
}

async fn cmd_click(
    conn: &zbus::Connection,
    a11y: &AccessibilityConnection,
    term: &str,
    repeats: u32,
) -> Result<(), String> {
    let n = find_node(conn, a11y, term, atspi::Interface::Action).await?;
    let p = ActionProxy::builder(conn)
        .destination(n.dest.clone())
        .map_err(|e| e.to_string())?
        .path(n.path.clone())
        .map_err(|e| e.to_string())?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(|e| e.to_string())?;
    let actions = p.get_actions().await.map_err(|e| e.to_string())?;
    let mut lat = Vec::new();
    let mut ok_all = true;
    for _ in 0..repeats.max(1) {
        let t = Instant::now();
        let ok = p.do_action(0).await.map_err(|e| e.to_string())?;
        lat.push(t.elapsed().as_secs_f64() * 1000.0);
        ok_all &= ok;
    }
    out(serde_json::json!({"ok": ok_all, "op": "click", "name": n.name, "role": n.role,
        "actions": actions.len(), "lat_ms": lat}));
    Ok(())
}

async fn cmd_type(
    conn: &zbus::Connection,
    a11y: &AccessibilityConnection,
    term: &str,
    text: &str,
    repeats: u32,
) -> Result<(), String> {
    let n = find_node(conn, a11y, term, atspi::Interface::EditableText).await?;
    let p = EditableTextProxy::builder(conn)
        .destination(n.dest.clone())
        .map_err(|e| e.to_string())?
        .path(n.path.clone())
        .map_err(|e| e.to_string())?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(|e| e.to_string())?;
    let mut lat = Vec::new();
    let mut ok_all = true;
    for _ in 0..repeats.max(1) {
        let t = Instant::now();
        let ok = p.set_text_contents(text).await.map_err(|e| e.to_string())?;
        lat.push(t.elapsed().as_secs_f64() * 1000.0);
        ok_all &= ok;
    }
    out(serde_json::json!({"ok": ok_all, "op": "type", "name": n.name, "role": n.role, "text": text, "lat_ms": lat}));
    Ok(())
}

async fn cmd_focus(
    conn: &zbus::Connection,
    a11y: &AccessibilityConnection,
    term: &str,
) -> Result<(), String> {
    let n = find_node(conn, a11y, term, atspi::Interface::Component).await?;
    let p = ComponentProxy::builder(conn)
        .destination(n.dest.clone())
        .map_err(|e| e.to_string())?
        .path(n.path.clone())
        .map_err(|e| e.to_string())?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(|e| e.to_string())?;
    let t = Instant::now();
    let ok = p.grab_focus().await.map_err(|e| e.to_string())?;
    out(serde_json::json!({"ok": ok, "op": "focus", "name": n.name, "lat_ms": t.elapsed().as_secs_f64() * 1000.0}));
    Ok(())
}

fn stats(lat: &[f64]) -> serde_json::Value {
    let mut v = lat.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = v.len();
    serde_json::json!({
        "n": n,
        "min_ms": v.first().copied().unwrap_or(0.0),
        "median_ms": if n > 0 { v[n / 2] } else { 0.0 },
        "max_ms": v.last().copied().unwrap_or(0.0),
    })
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("usage: m0-atspi <list|dump|find|extents|text|click|type|focus|bench> ...");
        std::process::exit(2);
    }
    block_on(async {
        let a11y = match AccessibilityConnection::new().await {
            Ok(a) => a,
            Err(e) => {
                out(err(e));
                return;
            }
        };
        let conn = a11y.connection().clone();
        let r = match args[0].as_str() {
            "list" => {
                cmd_list(&conn, &a11y).await;
                Ok(())
            }
            "dump" => {
                let term = args.get(1).map(String::as_str).unwrap_or("");
                let depth = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(3);
                cmd_dump(&conn, &a11y, term, depth).await;
                Ok(())
            }
            "find" => {
                cmd_find(&conn, &a11y, args.get(1).map(String::as_str).unwrap_or("")).await;
                Ok(())
            }
            "extents" => {
                cmd_extents(&conn, &a11y, args.get(1).map(String::as_str).unwrap_or(""), args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1)).await
            }
            "text" => {
                cmd_text(&conn, &a11y, args.get(1).map(String::as_str).unwrap_or(""), args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1)).await
            }
            "click" => {
                cmd_click(&conn, &a11y, args.get(1).map(String::as_str).unwrap_or(""), args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1)).await
            }
            "type" => {
                cmd_type(&conn, &a11y, args.get(1).map(String::as_str).unwrap_or(""), args.get(2).map(String::as_str).unwrap_or(""), args.get(3).and_then(|s| s.parse().ok()).unwrap_or(1)).await
            }
            "focus" => cmd_focus(&conn, &a11y, args.get(1).map(String::as_str).unwrap_or("")).await,
            "bench" => {
                let term = args.get(1).map(String::as_str).unwrap_or("");
                let op = args.get(2).map(String::as_str).unwrap_or("extents");
                let n: u32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(20);
                let text = args.get(4).map(String::as_str).unwrap_or("bench");
                let t = Instant::now();
                match op {
                    "extents" => cmd_extents(&conn, &a11y, term, n).await,
                    "text" => cmd_text(&conn, &a11y, term, n).await,
                    "click" => cmd_click(&conn, &a11y, term, n).await,
                    "type" => cmd_type(&conn, &a11y, term, text, n).await,
                    other => Err(format!("unknown bench op {other}")),
                }.map(|_| {
                    out(serde_json::json!({"ok": true, "op": format!("bench {op}"), "total_ms": t.elapsed().as_secs_f64() * 1000.0}));
                })
            }
            other => Err(format!("unknown command {other}")),
        };
        if let Err(e) = r {
            out(err(e));
            std::process::exit(1);
        }
    });
}
