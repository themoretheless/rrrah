//! The tag editor: four text fields plus rating and favorite.
//!
//! All state transitions are pure and tested without a window; the main loop
//! only routes keys, draws the panel and applies the result to the catalog.
#![allow(clippy::missing_errors_doc)]

use rrrah_catalog::ClearScope;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditField {
    Year,
    City,
    Album,
    Keyword,
}

impl EditField {
    pub const ALL: [Self; 4] = [Self::Year, Self::City, Self::Album, Self::Keyword];

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Year => "YEAR",
            Self::City => "CITY",
            Self::Album => "ADD ALBUM",
            Self::Keyword => "ADD KEYWORD",
        }
    }

    #[must_use]
    pub fn placeholder(self) -> &'static str {
        match self {
            Self::Year => "2023",
            Self::City => "Tbilisi",
            Self::Album => "album (or -remove)",
            Self::Keyword => "keyword (or -remove)",
        }
    }

    #[must_use]
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|field| *field == self).unwrap_or(0)
    }
}

/// Values the editor starts from, taken from the selected catalog row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorSeed {
    pub asset_id: i64,
    pub uuid: String,
    pub filename: String,
    pub year: Option<i32>,
    pub city: Option<String>,
    pub favorite: bool,
    pub rating: Option<u8>,
}

#[derive(Debug, Clone)]
pub struct Editor {
    pub asset_id: i64,
    pub uuid: String,
    pub filename: String,
    pub fields: [String; 4],
    pub focus: usize,
    pub rating: Option<u8>,
    pub favorite: bool,
    pub error: Option<String>,
    original_year: Option<i32>,
    original_city: Option<String>,
    original_rating: Option<u8>,
}

impl Editor {
    #[must_use]
    pub fn new(seed: &EditorSeed) -> Self {
        let year = seed.year.map(|year| year.to_string()).unwrap_or_default();
        let city = seed.city.clone().unwrap_or_default();
        Self {
            asset_id: seed.asset_id,
            uuid: seed.uuid.clone(),
            filename: seed.filename.clone(),
            fields: [year, city, String::new(), String::new()],
            focus: 0,
            rating: seed.rating,
            favorite: seed.favorite,
            error: None,
            original_year: seed.year,
            original_city: seed.city.clone(),
            original_rating: seed.rating,
        }
    }

    #[must_use]
    pub fn focus_field(&self) -> EditField {
        EditField::ALL[self.focus.min(EditField::ALL.len() - 1)]
    }

    pub fn next_field(&mut self) {
        self.focus = (self.focus + 1) % EditField::ALL.len();
        self.error = None;
    }

    pub fn previous_field(&mut self) {
        self.focus = (self.focus + EditField::ALL.len() - 1) % EditField::ALL.len();
        self.error = None;
    }

    pub fn focus_field_at(&mut self, field: EditField) {
        self.focus = field.index();
        self.error = None;
    }

    /// Appends one printable character to the focused field. The year field
    /// accepts digits only, so a stray letter cannot make the field invalid.
    pub fn push_char(&mut self, character: char) {
        if character.is_control() || (character.is_whitespace() && character != ' ') {
            return;
        }
        let focused = self.focus_field();
        if focused == EditField::Year && !character.is_ascii_digit() {
            return;
        }
        let value = &mut self.fields[self.focus];
        if value.chars().count() >= 80 {
            return;
        }
        value.push(character);
        self.error = None;
    }

    pub fn backspace(&mut self) {
        let value = &mut self.fields[self.focus];
        value.pop();
        self.error = None;
    }

    pub fn cycle_rating(&mut self) {
        self.rating = match self.rating {
            None => Some(1),
            Some(5) => None,
            Some(value) => Some(value + 1),
        };
        self.error = None;
    }

    pub fn toggle_favorite(&mut self) {
        self.favorite = !self.favorite;
        self.error = None;
    }

    pub fn year_value(&self) -> Result<Option<i32>, String> {
        let text = self.fields[EditField::Year.index()].trim();
        if text.is_empty() {
            return Ok(None);
        }
        let year: i32 = text.parse().map_err(|_| "YEAR MUST BE A NUMBER".to_owned())?;
        if !(1..=9999).contains(&year) {
            return Err("YEAR MUST BE 1..9999".to_owned());
        }
        Ok(Some(year))
    }

    #[must_use]
    pub fn city_value(&self) -> Option<&str> {
        let text = self.fields[EditField::City.index()].trim();
        (!text.is_empty()).then_some(text)
    }

    #[must_use]
    pub fn album_value(&self) -> Option<&str> {
        let text = self.fields[EditField::Album.index()].trim();
        (!text.is_empty() && !text.starts_with('-')).then_some(text)
    }

    #[must_use]
    pub fn album_remove_value(&self) -> Option<&str> {
        let text = self.fields[EditField::Album.index()].trim();
        let rest = text.strip_prefix('-')?.trim();
        (!rest.is_empty()).then_some(rest)
    }

    #[must_use]
    pub fn keyword_value(&self) -> Option<&str> {
        let text = self.fields[EditField::Keyword.index()].trim();
        (!text.is_empty() && !text.starts_with('-')).then_some(text)
    }

    #[must_use]
    pub fn keyword_remove_value(&self) -> Option<&str> {
        let text = self.fields[EditField::Keyword.index()].trim();
        let rest = text.strip_prefix('-')?.trim();
        (!rest.is_empty()).then_some(rest)
    }

    /// Which cleared fields must be removed from the sidecar, as opposed to
    /// only being absent from the catalog.
    #[must_use]
    pub fn clear_scope(&self, year: Option<i32>) -> ClearScope {
        ClearScope {
            dates: year.is_none() && self.original_year.is_some(),
            city: self.city_value().is_none() && self.original_city.is_some(),
            rating: self.rating.is_none() && self.original_rating.is_some(),
        }
    }

    #[must_use]
    pub fn has_changes(&self) -> bool {
        let year_changed = self
            .original_year
            .map(|year| year.to_string())
            .unwrap_or_default()
            != self.fields[EditField::Year.index()];
        let city_changed =
            self.original_city.clone().unwrap_or_default() != self.fields[EditField::City.index()];
        year_changed
            || city_changed
            || self.rating != self.original_rating
            || self.album_value().is_some()
            || self.album_remove_value().is_some()
            || self.keyword_value().is_some()
            || self.keyword_remove_value().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed() -> EditorSeed {
        EditorSeed {
            asset_id: 7,
            uuid: "A1".into(),
            filename: "IMG_0001.JPG".into(),
            year: Some(2020),
            city: Some("Tbilisi".into()),
            favorite: false,
            rating: Some(2),
        }
    }

    #[test]
    fn prefills_year_and_city() {
        let editor = Editor::new(&seed());
        assert_eq!(editor.fields[EditField::Year.index()], "2020");
        assert_eq!(editor.fields[EditField::City.index()], "Tbilisi");
        assert_eq!(editor.year_value().unwrap(), Some(2020));
        assert_eq!(editor.city_value(), Some("Tbilisi"));
        assert!(!editor.has_changes());
    }

    #[test]
    fn typing_and_backspace_edit_the_focused_field() {
        let mut editor = Editor::new(&seed());
        for _ in 0..4 {
            editor.backspace();
        }
        for character in "2021".chars() {
            editor.push_char(character);
        }
        assert_eq!(editor.year_value().unwrap(), Some(2021));
        assert!(editor.has_changes());
        editor.push_char('x');
        assert_eq!(
            editor.fields[EditField::Year.index()],
            "2021",
            "year is digits only"
        );
        editor.next_field();
        assert_eq!(editor.focus_field(), EditField::City);
        editor.backspace();
        assert_eq!(editor.city_value(), Some("Tbilis"));
        editor.previous_field();
        assert_eq!(editor.focus_field(), EditField::Year);
        editor.previous_field();
        assert_eq!(editor.focus_field(), EditField::Keyword);
    }

    #[test]
    fn empty_year_is_undated_and_clears_the_date() {
        let mut editor = Editor::new(&seed());
        for _ in 0..4 {
            editor.backspace();
        }
        let year = editor.year_value().unwrap();
        assert_eq!(year, None);
        let clear = editor.clear_scope(year);
        assert!(clear.dates);
        assert!(!clear.city);
    }

    #[test]
    fn year_validation_rejects_zero_and_huge_values() {
        let mut editor = Editor::new(&seed());
        editor.focus_field_at(EditField::Year);
        for _ in 0..4 {
            editor.backspace();
        }
        for character in "0000".chars() {
            editor.push_char(character);
        }
        assert!(editor.year_value().is_err());
        for _ in 0..4 {
            editor.backspace();
        }
        for character in "99999".chars() {
            editor.push_char(character);
        }
        assert!(editor.year_value().is_err());
    }

    #[test]
    fn rating_cycles_and_favorite_toggles() {
        let mut editor = Editor::new(&seed());
        assert_eq!(editor.rating, Some(2));
        editor.cycle_rating();
        assert_eq!(editor.rating, Some(3));
        editor.cycle_rating();
        editor.cycle_rating();
        assert_eq!(editor.rating, Some(5));
        editor.cycle_rating();
        assert_eq!(editor.rating, None);
        assert!(editor.clear_scope(None).rating);
        editor.cycle_rating();
        assert_eq!(editor.rating, Some(1));
        editor.toggle_favorite();
        assert!(editor.favorite);
        assert!(editor.has_changes());
    }

    #[test]
    fn new_album_and_keyword_mark_changes() {
        let mut editor = Editor::new(&seed());
        editor.focus_field_at(EditField::Album);
        for character in "Trip".chars() {
            editor.push_char(character);
        }
        assert_eq!(editor.album_value(), Some("Trip"));
        assert!(editor.has_changes());
        editor.focus_field_at(EditField::Keyword);
        editor.push_char('x');
        assert_eq!(editor.keyword_value(), Some("x"));
    }

    #[test]
    fn clearing_city_is_reported_only_when_it_had_a_value() {
        let mut editor = Editor::new(&seed());
        editor.focus_field_at(EditField::City);
        for _ in 0.."Tbilisi".len() {
            editor.backspace();
        }
        assert!(editor.clear_scope(Some(2020)).city);
        let mut empty = Editor::new(&EditorSeed { city: None, ..seed() });
        empty.focus_field_at(EditField::City);
        assert!(!empty.clear_scope(Some(2020)).city, "nothing to clear");
    }

    #[test]
    fn text_fields_accept_spaces_while_year_stays_digits_only() {
        let mut editor = Editor::new(&EditorSeed { city: None, ..seed() });
        editor.focus_field_at(EditField::City);
        for character in "New York".chars() {
            editor.push_char(character);
        }
        assert_eq!(editor.city_value(), Some("New York"));
        editor.focus_field_at(EditField::Album);
        for character in "Summer Trip".chars() {
            editor.push_char(character);
        }
        assert_eq!(editor.album_value(), Some("Summer Trip"));
        editor.focus_field_at(EditField::Year);
        editor.push_char(' ');
        assert_eq!(editor.year_value().unwrap(), Some(2020));
    }

    #[test]
    fn minus_prefix_parses_album_and_keyword_removals() {
        let mut editor = Editor::new(&seed());
        editor.focus_field_at(EditField::Album);
        for ch in "-Old Album".chars() {
            editor.push_char(ch);
        }
        assert_eq!(editor.album_value(), None);
        assert_eq!(editor.album_remove_value(), Some("Old Album"));
        assert!(editor.has_changes());
        editor.focus_field_at(EditField::Keyword);
        for ch in "-blur".chars() {
            editor.push_char(ch);
        }
        assert_eq!(editor.keyword_value(), None);
        assert_eq!(editor.keyword_remove_value(), Some("blur"));
    }
}
