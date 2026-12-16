//! Native visual observations and accessibility grounding.
use super::{Element, Screenshot, WindowInfo};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub fn fingerprint(window: &WindowInfo, shot: &Screenshot) -> String {
    let mut digest = Sha256::new();
    digest.update(window.id.to_le_bytes());
    digest.update(window.pid.to_le_bytes());
    digest.update(shot.width.to_le_bytes());
    digest.update(shot.height.to_le_bytes());
    digest.update(shot.mime.as_bytes());
    digest.update(&shot.data);
    digest
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn controls(elements: &[Element]) -> Value {
    json!(elements
        .iter()
        .map(|e| json!({
            "id": e.id,
            "name": e.name,
            "role": e.role,
            "automation_id": e.automation_id,
            "rect": e.rect,
            "actions": e.actions,
        }))
        .collect::<Vec<_>>())
}

fn tokens(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .map(str::to_lowercase)
        .collect()
}

pub fn find(elements: &[Element], query: &str, limit: usize) -> Value {
    let words = tokens(query);
    if words.is_empty() {
        return json!([]);
    }
    let phrase = words.join(" ");
    let mut ranked: Vec<(u32, &Element)> = elements
        .iter()
        .filter_map(|e| {
            let name = tokens(&e.name).join(" ");
            let automation = tokens(&e.automation_id).join(" ");
            let role = tokens(&e.role).join(" ");
            let searchable = format!("{name} {automation} {role}");
            if !words.iter().all(|word| searchable.contains(word)) {
                return None;
            }
            let score = if name == phrase {
                100
            } else if automation == phrase {
                95
            } else if name.contains(&phrase) {
                80
            } else {
                50
            };
            Some((score + u32::from(!e.actions.is_empty()) * 5, e))
        })
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));
    json!(ranked
        .into_iter()
        .take(limit.min(20))
        .map(|(score, e)| json!({
            "id": e.id,
            "name": e.name,
            "role": e.role,
            "rect": e.rect,
            "actions": e.actions,
            "score": score,
        }))
        .collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::Rect;

    fn element(id: &str, name: &str, value: &str) -> Element {
        Element {
            id: id.into(),
            role: "Button".into(),
            name: name.into(),
            automation_id: id.into(),
            rect: Rect::default(),
            actions: vec!["invoke".into()],
            depth: 1,
            value: Some(value.into()),
        }
    }

    #[test]
    fn ranking_is_deterministic_and_never_searches_values() {
        let items = [
            element("1", "Salvar como", "secret"),
            element("2", "Salvar", "secret"),
        ];
        assert_eq!(find(&items, "SALVAR", 10)[0]["id"], "2");
        assert_eq!(find(&items, "secret", 10), json!([]));
        assert!(!controls(&items).to_string().contains("secret"));
        assert_eq!(find(&items, "!!!", 10), json!([]));
    }

    #[test]
    fn fingerprint_changes_with_pixels_or_window_identity() {
        let mut window = WindowInfo {
            id: 1,
            title: "test".into(),
            process: "notepad.exe".into(),
            pid: 42,
            rect: Rect::default(),
            minimized: false,
            foreground: false,
        };
        let mut shot = Screenshot {
            data: vec![1, 2, 3],
            mime: "image/jpeg",
            width: 10,
            height: 10,
        };
        let first = fingerprint(&window, &shot);
        assert_eq!(first.len(), 64);
        assert_eq!(first, fingerprint(&window, &shot));
        shot.data.push(4);
        assert_ne!(first, fingerprint(&window, &shot));
        shot.data.pop();
        window.pid += 1;
        assert_ne!(first, fingerprint(&window, &shot));
    }
}
