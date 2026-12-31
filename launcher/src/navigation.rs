#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Section {
    Favorites,
    Recent,
    All,
}

impl Section {
    pub(crate) const ORDER: [Section; 3] = [Section::Favorites, Section::Recent, Section::All];

    pub(crate) fn index(self) -> usize {
        match self {
            Section::Favorites => 0,
            Section::Recent => 1,
            Section::All => 2,
        }
    }

    pub(crate) fn from_index(index: usize) -> Section {
        Section::ORDER[index.min(2)]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Direction {
    Up,
    Down,
}

/// Переходит к ближайшей непустой секции в направлении; если её нет, остаётся на месте.
pub(crate) fn move_section(
    current: Section,
    direction: Direction,
    available: [bool; 3],
) -> Section {
    let start = current.index() as isize;
    let step: isize = match direction {
        Direction::Up => -1,
        Direction::Down => 1,
    };
    let mut index = start + step;
    while (0..3).contains(&index) {
        let candidate = Section::from_index(index as usize);
        if available[index as usize] {
            return candidate;
        }
        index += step;
    }
    current
}

#[cfg(test)]
mod tests {
    use super::{move_section, Direction, Section};

    #[test]
    fn down_moves_from_favorites_to_recent_then_all() {
        assert_eq!(
            move_section(Section::Favorites, Direction::Down, [true, true, true]),
            Section::Recent
        );
        assert_eq!(
            move_section(Section::Recent, Direction::Down, [true, true, true]),
            Section::All
        );
    }

    #[test]
    fn skips_empty_recent() {
        assert_eq!(
            move_section(Section::Favorites, Direction::Down, [true, false, true]),
            Section::All
        );
        assert_eq!(
            move_section(Section::All, Direction::Up, [true, false, true]),
            Section::Favorites
        );
    }

    #[test]
    fn skips_empty_favorites() {
        assert_eq!(
            move_section(Section::Recent, Direction::Up, [false, true, true]),
            Section::Recent
        );
        assert_eq!(
            move_section(Section::All, Direction::Up, [false, true, true]),
            Section::Recent
        );
    }

    #[test]
    fn stays_at_edges() {
        assert_eq!(
            move_section(Section::Favorites, Direction::Up, [true, true, true]),
            Section::Favorites
        );
        assert_eq!(
            move_section(Section::All, Direction::Down, [true, true, true]),
            Section::All
        );
    }
}
