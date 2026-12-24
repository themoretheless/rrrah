//! Sidebar facet row construction and ASCII label transliteration.
#![allow(clippy::match_same_arms, clippy::too_many_arguments)]

use std::collections::HashMap;

use rrrah_catalog::{Facets, RootInfo};

use super::{Filter, SidebarRow};

const MAX_FACET_ROWS: usize = 200;

pub(super) fn similar_row_label(progress: Option<(usize, usize)>) -> String {
    match progress {
        Some((done, total)) if total > 0 && done < total => format!("Similar ({done}/{total})"),
        _ => "Similar".to_owned(),
    }
}

pub(super) fn folder_display_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

pub(super) fn build_rows(
    facets: &Facets,
    total: u64,
    favorites: u64,
    rated: u64,
    duplicates: u64,
    similar: u64,
    visual_progress: Option<(usize, usize)>,
    root_infos: &[RootInfo],
    root_counts: &HashMap<i64, u64>,
) -> Vec<SidebarRow> {
    let mut rows = vec![
        SidebarRow::header("LIBRARY"),
        SidebarRow::facet("All photos".to_owned(), total, Filter::All),
        SidebarRow::facet("Favorites".to_owned(), favorites, Filter::Favorites),
        SidebarRow::duplicates(duplicates),
        SidebarRow::similar(similar, visual_progress),
    ];
    if rated > 0 {
        rows.push(SidebarRow::facet("Rated".to_owned(), rated, Filter::MinRating(1)));
    }
    rows.push(SidebarRow::settings());
    rows.push(SidebarRow::header("FOLDERS"));
    for root in root_infos {
        let count = root_counts.get(&root.id).copied().unwrap_or(0);
        rows.push(SidebarRow::facet(
            folder_display_name(&root.path),
            count,
            Filter::Root(root.id),
        ));
    }
    rows.push(SidebarRow::add_folder());
    if !facets.years.is_empty() {
        rows.push(SidebarRow::header("YEARS"));
        for year in &facets.years {
            if let Ok(value) = year.label.parse::<i32>() {
                rows.push(SidebarRow::facet(
                    year.label.clone(),
                    year.count,
                    Filter::Year(value),
                ));
            }
        }
    }
    if !facets.albums.is_empty() {
        rows.push(SidebarRow::header("ALBUMS"));
        for album in facets.albums.iter().take(MAX_FACET_ROWS) {
            rows.push(SidebarRow::facet(
                album.label.clone(),
                album.count,
                Filter::Album(album.label.clone()),
            ));
        }
    }
    if !facets.countries.is_empty() || !facets.cities.is_empty() {
        rows.push(SidebarRow::header("PLACES"));
        for country in facets.countries.iter().take(MAX_FACET_ROWS) {
            rows.push(SidebarRow::facet(
                country.label.clone(),
                country.count,
                Filter::Country(country.label.clone()),
            ));
        }
        for city in facets.cities.iter().take(MAX_FACET_ROWS) {
            if facets.countries.iter().any(|country| country.label == city.label) {
                continue;
            }
            rows.push(SidebarRow::facet(
                city.label.clone(),
                city.count,
                Filter::City(city.label.clone()),
            ));
        }
    }
    if !facets.persons.is_empty() {
        rows.push(SidebarRow::header("PEOPLE"));
        for person in facets.persons.iter().take(MAX_FACET_ROWS) {
            rows.push(SidebarRow::facet(
                person.label.clone(),
                person.count,
                Filter::Person(person.label.clone()),
            ));
        }
    }
    if !facets.keywords.is_empty() {
        rows.push(SidebarRow::header("KEYWORDS"));
        for keyword in facets.keywords.iter().take(MAX_FACET_ROWS) {
            rows.push(SidebarRow::facet(
                keyword.label.clone(),
                keyword.count,
                Filter::Keyword(keyword.label.clone()),
            ));
        }
    }
    rows
}

/// The browser's font is a 5x7 ASCII bitmap, so labels are transliterated for
/// display only. The catalog keeps the original Unicode names.
#[must_use]
pub fn ascii_label(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            'А' => out.push('A'),
            'Б' => out.push('B'),
            'В' => out.push('V'),
            'Г' => out.push('G'),
            'Д' => out.push('D'),
            'Е' | 'Ё' => out.push('E'),
            'Ж' => out.push_str("Zh"),
            'З' => out.push('Z'),
            'И' => out.push('I'),
            'Й' => out.push('J'),
            'К' => out.push('K'),
            'Л' => out.push('L'),
            'М' => out.push('M'),
            'Н' => out.push('N'),
            'О' => out.push('O'),
            'П' => out.push('P'),
            'Р' => out.push('R'),
            'С' => out.push('S'),
            'Т' => out.push('T'),
            'У' => out.push('U'),
            'Ф' => out.push('F'),
            'Х' => out.push('H'),
            'Ц' => out.push_str("Ts"),
            'Ч' => out.push_str("Ch"),
            'Ш' => out.push_str("Sh"),
            'Щ' => out.push_str("Shch"),
            'Ъ' | 'Ь' => {}
            'Ы' => out.push('Y'),
            'Э' => out.push('E'),
            'Ю' => out.push_str("Yu"),
            'Я' => out.push_str("Ya"),
            'а' => out.push('a'),
            'б' => out.push('b'),
            'в' => out.push('v'),
            'г' => out.push('g'),
            'д' => out.push('d'),
            'е' | 'ё' => out.push('e'),
            'ж' => out.push_str("zh"),
            'з' => out.push('z'),
            'и' => out.push('i'),
            'й' => out.push('j'),
            'к' => out.push('k'),
            'л' => out.push('l'),
            'м' => out.push('m'),
            'н' => out.push('n'),
            'о' => out.push('o'),
            'п' => out.push('p'),
            'р' => out.push('r'),
            'с' => out.push('s'),
            'т' => out.push('t'),
            'у' => out.push('u'),
            'ф' => out.push('f'),
            'х' => out.push('h'),
            'ц' => out.push_str("ts"),
            'ч' => out.push_str("ch"),
            'ш' => out.push_str("sh"),
            'щ' => out.push_str("shch"),
            'ъ' | 'ь' => {}
            'ы' => out.push('y'),
            'э' => out.push('e'),
            'ю' => out.push_str("yu"),
            'я' => out.push_str("ya"),
            '—' | '–' => out.push('-'),
            '«' | '»' | '“' | '”' => out.push('"'),
            '’' | '‘' => out.push('\''),
            other if other.is_ascii() => out.push(other),
            other if other.is_whitespace() => out.push(' '),
            _ => out.push('?'),
        }
    }
    out
}
