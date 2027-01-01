//! Чистая логика лаунчера без Android/JNI: её можно тестировать на хосте.
#![allow(dead_code)]

use std::collections::BTreeSet;

pub const RECENTS_LIMIT: usize = 8;
pub const ICON_CACHE_LIMIT: usize = 64;

pub fn roles_ready_for_package_actions(
    snapshot_available: bool,
    role_discovery_complete: bool,
) -> bool {
    snapshot_available && role_discovery_complete
}

/// Разбирает строку SharedPreferences (по строке на элемент), убирая пустые и дубликаты.
pub fn parse_list(text: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter(|line| seen.insert(line.to_string()))
        .map(str::to_string)
        .collect()
}

pub fn parse_favorites(text: &str, installed: &BTreeSet<String>) -> Vec<String> {
    parse_list(text)
        .into_iter()
        .filter(|package| installed.contains(package))
        .collect()
}

pub fn parse_recents(text: &str, installed: &BTreeSet<String>) -> Vec<String> {
    parse_list(text)
        .into_iter()
        .filter(|package| installed.contains(package))
        .take(RECENTS_LIMIT)
        .collect()
}

pub fn parse_hidden(text: &str) -> Vec<String> {
    parse_list(text)
}

/// Повторный запуск поднимает приложение наверх; размер ограничен.
pub fn push_recent(recents: &mut Vec<String>, package: &str, limit: usize) {
    recents.retain(|item| item != package);
    recents.insert(0, package.to_string());
    recents.truncate(limit);
}

pub fn toggle_favorite(favorites: &mut Vec<String>, package: &str) -> bool {
    if let Some(position) = favorites.iter().position(|item| item == package) {
        favorites.remove(position);
        false
    } else {
        favorites.push(package.to_string());
        true
    }
}

/// Индекс после удаления/скрытия элемента: ближайший допустимый, иначе 0.
pub fn clamp_index(index: usize, len: usize) -> usize {
    if len == 0 {
        0
    } else {
        index.min(len - 1)
    }
}

/// Какие пакеты из ряда нужно запросить для загрузки иконок: выбранный и соседи.
#[allow(clippy::reversed_empty_ranges)]
pub fn icon_request_window(
    len: usize,
    selected: usize,
    radius: usize,
) -> std::ops::RangeInclusive<usize> {
    if len == 0 {
        return 1..=0;
    }
    let center = clamp_index(selected, len);
    center.saturating_sub(radius)..=(center + radius).min(len - 1)
}

/// Пакеты для вытеснения из LRU-кеша: самые старые, не входящие в защищённый набор.
pub fn lru_evictions(
    last_used: &[(String, u64)],
    limit: usize,
    keep: &BTreeSet<String>,
) -> Vec<String> {
    if last_used.len() <= limit {
        return Vec::new();
    }
    let mut sorted: Vec<&(String, u64)> = last_used.iter().collect();
    sorted.sort_by_key(|(_, stamp)| *stamp);
    let overflow = last_used.len() - limit;
    sorted
        .into_iter()
        .filter(|(package, _)| !keep.contains(package))
        .take(overflow)
        .map(|(package, _)| package.clone())
        .collect()
}

/// Индекс выбранного пакета в текущей секции; если его нет — ближайший допустимый.
pub fn restore_selection(packages: &[String], wanted: Option<&str>, fallback: usize) -> usize {
    if packages.is_empty() {
        return 0;
    }
    if let Some(wanted) = wanted {
        if let Some(index) = packages.iter().position(|package| package == wanted) {
            return index;
        }
    }
    clamp_index(fallback, packages.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn favorites_keep_order_drop_missing_and_duplicates() {
        let installed = set(&["a", "b", "c"]);
        assert_eq!(
            parse_favorites("c\nmissing\nc\n\na\n", &installed),
            vec!["c", "a"]
        );
    }

    #[test]
    fn recents_are_mru_bounded_and_filtered() {
        let mut recents = Vec::new();
        for package in ["a", "b", "c", "a"] {
            push_recent(&mut recents, package, 2);
        }
        assert_eq!(recents, vec!["a", "c"]);
        assert_eq!(
            parse_recents("x\na\nx\nb\nc", &set(&["a", "b", "c"])),
            vec!["a", "b", "c"]
        );
    }

    #[test]
    fn favorites_toggle_roundtrip() {
        let mut favorites = Vec::new();
        assert!(toggle_favorite(&mut favorites, "a"));
        assert!(toggle_favorite(&mut favorites, "b"));
        assert!(!toggle_favorite(&mut favorites, "a"));
        assert_eq!(favorites, vec!["b"]);
    }

    #[test]
    fn selection_restores_by_package_or_clamps() {
        let packages = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        assert_eq!(restore_selection(&packages, Some("c"), 0), 2);
        assert_eq!(restore_selection(&packages, Some("missing"), 9), 2);
        assert_eq!(restore_selection(&[], Some("a"), 3), 0);
        assert_eq!(clamp_index(5, 0), 0);
    }

    #[test]
    fn icon_window_stays_in_bounds() {
        assert_eq!(icon_request_window(10, 0, 2), 0..=2);
        assert_eq!(icon_request_window(10, 9, 2), 7..=9);
        assert_eq!(icon_request_window(3, 1, 5), 0..=2);
        assert!(icon_request_window(0, 0, 2).is_empty());
    }

    #[test]
    fn package_actions_require_a_snapshot_with_complete_role_discovery() {
        assert!(!roles_ready_for_package_actions(false, false));
        assert!(!roles_ready_for_package_actions(false, true));
        assert!(!roles_ready_for_package_actions(true, false));
        assert!(roles_ready_for_package_actions(true, true));
    }

    #[test]
    fn lru_evicts_oldest_not_protected() {
        let entries = vec![
            ("a".to_string(), 1),
            ("b".to_string(), 2),
            ("c".to_string(), 3),
            ("d".to_string(), 4),
        ];
        let keep = set(&["a"]);
        assert_eq!(lru_evictions(&entries, 2, &keep), vec!["b", "c"]);
        assert!(lru_evictions(&entries, 4, &keep).is_empty());
    }
}
