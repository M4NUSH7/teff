//! The spacing table of the full screen: every column and row count a screen uses, in one place, and the size classes that change some of them.

// [SOT:tui:space] the spacing table (screen, prompt, menus, lists) and the size classes

// ---- screen and conversation ----

/// The bar of a block, on every row of it: column 0 of the block.
#[cfg(test)]
pub const BAR: u16 = 0;
/// The mark of a tool, a note, a job: column 1.
pub const MARK: u16 = 1;
/// The text of everything (messages, answers, tools, notes, prompt, foot row): column 3.
pub const TEXT: u16 = 3;
/// Free columns right of the text in a block.
pub const GAP_R: u16 = 3;
/// The widest text.
pub const PROSE: u16 = 104;
/// The ground of a block starts at column 0 and runs to the last column, on all rows.
#[cfg(test)]
pub const GROUND: u16 = 0;
/// Blank rows inside a block, above and below.
pub const PAD: u16 = 1;
/// Blank rows between two blocks.
pub const BETWEEN: u16 = 1;
/// Blank rows between two tool rows.
#[cfg(test)]
pub const BETWEEN_TOOLS: u16 = 0;
/// The stop hint of the working line ends this many columns before the right edge.
pub const WORK_HINT: u16 = 3;
/// Between the name and the target, and between the target and the result of a tool.
pub const GAP_CELL: u16 = 2;

// ---- prompt, question, foot row ----

/// A button has this many spaces on each side of its text.
pub const BUTTON_PAD: u16 = 1;
/// Columns between two buttons.
pub const BUTTON: u16 = 2;
/// The foot row starts at this column (the text column).
pub const FOOT_X: u16 = 3;
/// The prompt is at most this wide on the first screen.
pub const HOME_W_MAX: u16 = 76;
/// The prompt on the first screen leaves this many columns free in all.
pub const HOME_W_LESS: u16 = 4;
/// The big logo needs an area at least this wide.
pub const LOGO_BIG_W: u16 = 44;
/// The big logo needs this many rows more than the prompt is high.
pub const LOGO_BIG_PLUS: u16 = 13;
/// The small logo needs this many rows more than the prompt is high.
pub const LOGO_SMALL_PLUS: u16 = 8;
/// Rows of the big logo.
pub const LOGO_BIG_ROWS: u16 = 7;
/// Rows of the small logo.
pub const LOGO_SMALL_ROWS: u16 = 4;
/// Prompt rows kept at least when the rows allow it.
pub const PROMPT_MAX_MIN: u16 = 6;
/// Prompt rows at most in a tiny screen.
pub const PROMPT_MAX_TINY: u16 = 2;

// ---- menus ----

/// A panel is `PANEL_W[kind]` wide: small, list, wide list, settings.
pub const PANEL_W: [u16; 4] = [64, 70, 76, 88];
/// A list without controls grows to its longest row, at most this wide.
pub const PANEL_GROW: u16 = 120;
/// A panel is never wider than the width less this.
pub const PANEL_LESS_W: u16 = 4;
/// A panel is never taller than the rows less this.
pub const PANEL_LESS_H: u16 = 2;
/// The inset of the title, tabs, search, text and key row.
pub const IN: u16 = 4;
/// The bar of the chosen row: column 0 of the panel.
pub const ROW_BAR: u16 = 0;
/// The mark of a row: column 2 of the panel.
pub const ROW_MARK: u16 = 2;
/// The text of a row: column 4 of the panel.
pub const ROW_TEXT: u16 = 4;
/// The tint of the chosen row starts at this column and runs over the full panel width.
#[cfg(test)]
pub const ROW_TINT: u16 = 0;
/// Columns between cells, tabs and keys of the key row.
pub const CELL: u16 = 3;
/// The width of the value column at the right.
pub const VALUE: u16 = 18;
/// The narrowest value column when the text is under `VALUE_WIDE_FROM` columns.
pub const VALUE_MIN: u16 = 12;
/// The widest value column when the text is under `VALUE_WIDE_FROM` columns.
pub const VALUE_MAX: u16 = 22;
/// From this many text columns the value column is `VALUE` wide.
pub const VALUE_WIDE_FROM: u16 = 56;
/// Columns kept free between the longest label and the value column in a narrow panel.
pub const VALUE_NARROW_GAP: u16 = 3;
/// The toggle or slider ends this many columns before the value column.
pub const TRACK: u16 = 4;
/// The room that a toggle or slider and its arrows take left of the value column.
pub const TRACK_ROOM: u16 = 18;
/// Rows of the reading box under the list.
pub const READ_BOX: u16 = 3;
/// Rows of the reading box in a tiny screen.
pub const READ_BOX_TINY: u16 = 1;
/// A list shows at least this many rows at 60x15.
pub const MIN_LIST: u16 = 5;

// ---- lists and panels ----

/// Rows of the `/` list; more are counted as `+N more`.
pub const SLASH_MAX: u16 = 10;
/// The label column of the `/` list is at least this wide before the gap.
pub const SLASH_LABEL_MIN: u16 = 14;
/// Rows of the activity panel, least value of the larger of the two terms.
pub const ACT_MIN: u16 = 12;
/// The activity panel leaves this many rows free in a tiny screen.
pub const ACT_TINY_LESS: u16 = 5;
/// The activity panel leaves this many rows free otherwise.
pub const ACT_LESS: u16 = 8;
/// The rows of the activity panel are at most as wide as the prose.
pub const ACT_ROW: u16 = PROSE;
/// `esc` of the activity panel ends this many columns before the right edge.
pub const ACT_ESC: u16 = 3;
/// What stands behind a panel is dimmed: text and ground, as factors of the colour.
#[cfg(test)]
pub const DIM: (f32, f32) = (0.38, 0.6);
/// The factor of the text behind a panel.
pub const DIM_TEXT: f32 = 0.38;
/// The factor of the ground behind a panel.
pub const DIM_GROUND: f32 = 0.6;

// ---- size classes ----

/// Under this many rows the screen is tiny.
pub const TINY_BELOW: u16 = 20;
/// From this many rows the screen is mid.
pub const MID_FROM: u16 = 22;
/// From this many rows the screen is full.
pub const FULL_FROM: u16 = 24;
/// From this many columns the screen is wide.
pub const WIDE_FROM: u16 = 100;

/// The class of a screen by its rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// Under 20 rows.
    Tiny,
    /// 20 and 21 rows.
    Low,
    /// 22 and 23 rows.
    Mid,
    /// 24 rows and more.
    Full,
}

/// The kinds of panel by width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Small,
    #[cfg(test)]
    List,
    WideList,
    Settings,
}

impl Panel {
    /// The width of this kind before the screen limits it.
    pub fn width(self) -> u16 {
        match self {
            Panel::Small => PANEL_W[0],
            #[cfg(test)]
            Panel::List => PANEL_W[1],
            Panel::WideList => PANEL_W[2],
            Panel::Settings => PANEL_W[3],
        }
    }
}

/// The logo of the first screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Logo {
    Big,
    Small,
    Hidden,
}

impl Logo {
    /// Rows of the logo.
    pub fn rows(self) -> u16 {
        match self {
            Logo::Big => LOGO_BIG_ROWS,
            Logo::Small => LOGO_SMALL_ROWS,
            Logo::Hidden => 0,
        }
    }

    /// Blank rows between the logo and the prompt.
    pub fn gap(self) -> u16 {
        match self {
            Logo::Big => 2,
            Logo::Small => 1,
            Logo::Hidden => 0,
        }
    }

    /// Rows under the prompt: the foot row, and one more under the big logo.
    pub fn below(self) -> u16 {
        match self {
            Logo::Big => 2,
            Logo::Small | Logo::Hidden => 1,
        }
    }
}

/// The size of the screen in columns and rows, and what its class changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
}

impl Size {
    pub fn of(cols: u16, rows: u16) -> Size {
        Size { cols, rows }
    }

    /// The class by rows.
    pub fn class(self) -> Class {
        match self.rows {
            0..TINY_BELOW => Class::Tiny,
            TINY_BELOW..MID_FROM => Class::Low,
            MID_FROM..FULL_FROM => Class::Mid,
            _ => Class::Full,
        }
    }

    /// Under 20 rows.
    pub fn tiny(self) -> bool {
        self.class() == Class::Tiny
    }

    /// 20 and 21 rows.
    #[cfg(test)]
    pub fn low(self) -> bool {
        self.class() == Class::Low
    }

    /// 22 and 23 rows.
    pub fn mid(self) -> bool {
        self.class() == Class::Mid
    }

    /// 24 rows and more.
    pub fn full(self) -> bool {
        self.class() == Class::Full
    }

    /// 100 columns and more.
    pub fn wide(self) -> bool {
        self.cols >= WIDE_FROM
    }

    /// `OUTER_X`: columns left and right of everything: 2 when wide, else 1.
    pub fn outer_x(self) -> u16 {
        if self.wide() { 2 } else { 1 }
    }

    /// `OUTER_Y`: blank rows at the top and the bottom: 1 when full, else 0.
    #[cfg(test)]
    pub fn outer_y(self) -> u16 {
        u16::from(self.full())
    }

    /// The columns inside `OUTER_X`.
    pub fn area_w(self) -> u16 {
        self.cols.saturating_sub(2 * self.outer_x())
    }

    /// The rows inside `OUTER_Y`.
    #[cfg(test)]
    pub fn area_h(self) -> u16 {
        self.rows.saturating_sub(2 * self.outer_y())
    }

    /// `PROMPT_TOP`: padding above the text: 1, tiny 0.
    pub fn prompt_top(self) -> u16 {
        u16::from(!self.tiny())
    }

    /// `PROMPT_MID`: the blank row before the model line or the buttons: 1, tiny 0.
    pub fn prompt_mid(self) -> u16 {
        u16::from(!self.tiny())
    }

    /// `PROMPT_BOTTOM`: padding below: 1 in mid and full, else 0.
    pub fn prompt_bottom(self) -> u16 {
        u16::from(self.mid() || self.full())
    }

    /// `PROMPT_MAX`: most rows of typed text: tiny 2, else the larger of 6 and a third of the rows.
    pub fn prompt_max(self) -> u16 {
        if self.tiny() {
            PROMPT_MAX_TINY
        } else {
            PROMPT_MAX_MIN.max(self.rows / 3)
        }
    }

    /// `FOOT_GAP`: the blank row above the foot row: 1 when full, else 0.
    pub fn foot_gap(self) -> u16 {
        u16::from(self.full())
    }

    /// `HOME_W`: the width of the prompt on the first screen: the smaller of 76 and the width inside `OUTER_X` less 4.
    pub fn home_w(self) -> u16 {
        HOME_W_MAX.min(self.area_w().saturating_sub(HOME_W_LESS))
    }

    /// `LOGO`: the big logo from 44 columns and the prompt height + 13 rows, the small logo from the prompt height + 8 rows, else none (the area inside `OUTER_X` and `OUTER_Y` counts).
    #[cfg(test)]
    pub fn logo(self, prompt_h: u16) -> Logo {
        let (w, h) = (self.area_w(), self.area_h());
        if w >= LOGO_BIG_W && h >= prompt_h.saturating_add(LOGO_BIG_PLUS) {
            Logo::Big
        } else if h >= prompt_h.saturating_add(LOGO_SMALL_PLUS) {
            Logo::Small
        } else {
            Logo::Hidden
        }
    }

    /// `PANEL_W`: the width of a panel of this kind, never more than the width less 4.
    pub fn panel_w(self, kind: Panel) -> u16 {
        kind.width().min(self.cols.saturating_sub(PANEL_LESS_W))
    }

    /// `PANEL_GROW`: the width of a panel whose rows have no controls and whose longest row is `longest` columns: it grows to the row and its two insets, at most 120.
    pub fn panel_grown(self, kind: Panel, longest: usize) -> u16 {
        let want = (2 * usize::from(IN) + longest).min(usize::from(PANEL_GROW));
        let want = u16::try_from(want).unwrap_or(PANEL_GROW);
        kind.width().max(want).min(self.cols.saturating_sub(PANEL_LESS_W))
    }

    /// `PANEL_H`: the height of a panel whose content is `content` rows: at most the rows less 2.
    pub fn panel_h(self, content: u16) -> u16 {
        content.min(self.rows.saturating_sub(PANEL_LESS_H))
    }

    /// `PANEL_H`: the first row of a panel `h` rows high: centred on the whole screen, tiny from row 1.
    pub fn panel_y(self, h: u16) -> u16 {
        if self.tiny() {
            1
        } else {
            1u16.max(self.rows.saturating_sub(h) / 2)
        }
    }

    /// The blank rows between title, tabs, search and list: 1 each from 22 rows, 0 under it.
    pub fn menu_gap(self) -> u16 {
        u16::from(self.mid() || self.full())
    }

    /// `READ_BOX`: rows of the reading box: 3, tiny 1.
    pub fn read_box(self) -> u16 {
        if self.tiny() { READ_BOX_TINY } else { READ_BOX }
    }

    /// `ACT_H`: the height of the activity panel: tiny the rows less 5, else the smaller of the rows less 8 and the larger of 12 and a third of the rows.
    pub fn act_h(self) -> u16 {
        if self.tiny() {
            self.rows.saturating_sub(ACT_TINY_LESS)
        } else {
            self.rows.saturating_sub(ACT_LESS).min(ACT_MIN.max(self.rows / 3))
        }
    }

    /// `ACT_PAD`: padding rows of the activity panel: 1, tiny 0.
    pub fn act_pad(self) -> u16 {
        u16::from(!self.tiny())
    }
}

/// `VALUE`: the width of the value column for a text area of `tw` columns whose longest label with a value is `longest` columns: 18 from 56 columns, else the rest after the longest label, 12 to 22.
pub fn value_w(tw: usize, longest: usize) -> usize {
    if tw >= usize::from(VALUE_WIDE_FROM) {
        return usize::from(VALUE);
    }
    let rest = tw
        .saturating_sub(usize::from(VALUE_NARROW_GAP))
        .saturating_sub(longest);
    rest.clamp(usize::from(VALUE_MIN), usize::from(VALUE_MAX))
}

/// `SLASH_LABEL`: the label column of the `/` list: the longest label, at least 14, plus 3.
pub fn slash_label(longest: usize) -> usize {
    longest.max(usize::from(SLASH_LABEL_MIN)) + usize::from(CELL)
}

/// `WORK_HINT`: the column where the stop hint of the working line starts when it is `hint_w` wide, or `None` when it does not fit after the `used` columns the line already holds and one blank column.
pub fn work_hint_at(width: usize, used: usize, hint_w: usize) -> Option<usize> {
    let start = width.checked_sub(usize::from(WORK_HINT) + hint_w)?;
    (start > used).then_some(start)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZES: [(u16, u16); 6] = [(60, 15), (80, 20), (80, 22), (80, 24), (120, 36), (188, 50)];

    fn at(i: usize) -> Size {
        Size::of(SIZES[i].0, SIZES[i].1)
    }

    #[test]
    fn classes_follow_the_rows_and_the_columns() {
        let class = |rows| Size::of(80, rows).class();
        assert_eq!(class(0), Class::Tiny);
        assert_eq!(class(19), Class::Tiny);
        assert_eq!(class(20), Class::Low);
        assert_eq!(class(21), Class::Low);
        assert_eq!(class(22), Class::Mid);
        assert_eq!(class(23), Class::Mid);
        assert_eq!(class(24), Class::Full);
        assert_eq!(class(400), Class::Full);
        assert!(!Size::of(99, 24).wide());
        assert!(Size::of(100, 24).wide());
        let s = at(0);
        assert!(s.tiny() && !s.low() && !s.mid() && !s.full());
        let s = at(1);
        assert!(!s.tiny() && s.low() && !s.mid() && !s.full());
        let s = at(2);
        assert!(!s.tiny() && !s.low() && s.mid() && !s.full());
        let s = at(3);
        assert!(!s.tiny() && !s.low() && !s.mid() && s.full());
    }

    #[test]
    fn fixed_numbers_are_those_of_the_table() {
        assert_eq!((BAR, MARK, TEXT, GAP_R, PROSE, GROUND), (0, 1, 3, 3, 104, 0));
        assert_eq!((PAD, BETWEEN, BETWEEN_TOOLS, WORK_HINT, GAP_CELL), (1, 1, 0, 3, 2));
        assert_eq!((BUTTON_PAD, BUTTON, FOOT_X), (1, 2, 3));
        assert_eq!(PANEL_W, [64, 70, 76, 88]);
        assert_eq!((PANEL_GROW, IN, ROW_BAR, ROW_MARK, ROW_TEXT, ROW_TINT), (120, 4, 0, 2, 4, 0));
        assert_eq!((CELL, VALUE, TRACK, MIN_LIST, SLASH_MAX), (3, 18, 4, 5, 10));
        assert_eq!(DIM, (DIM_TEXT, DIM_GROUND));
        assert!((DIM_TEXT - 0.38).abs() < f32::EPSILON);
        assert!((DIM_GROUND - 0.6).abs() < f32::EPSILON);
        assert_eq!(ACT_ROW, PROSE);
        assert_eq!(ACT_ESC, 3);
    }

    #[test]
    fn outer_and_prompt_numbers_at_six_sizes() {
        // (outer_x, outer_y, top, mid, bottom, max, foot_gap, home_w)
        let want = [
            (1, 0, 0, 0, 0, 2, 0, 54),
            (1, 0, 1, 1, 0, 6, 0, 74),
            (1, 0, 1, 1, 1, 7, 0, 74),
            (1, 1, 1, 1, 1, 8, 1, 74),
            (2, 1, 1, 1, 1, 12, 1, 76),
            (2, 1, 1, 1, 1, 16, 1, 76),
        ];
        for (i, w) in want.iter().enumerate() {
            let s = at(i);
            let got = (
                s.outer_x(),
                s.outer_y(),
                s.prompt_top(),
                s.prompt_mid(),
                s.prompt_bottom(),
                s.prompt_max(),
                s.foot_gap(),
                s.home_w(),
            );
            assert_eq!(got, *w, "{}x{}", s.cols, s.rows);
        }
    }

    #[test]
    fn menu_numbers_at_six_sizes() {
        // (panel small, panel settings, menu_gap, read_box, act_h, act_pad)
        let want = [
            (56, 56, 0, 1, 10, 0),
            (64, 76, 0, 3, 12, 1),
            (64, 76, 1, 3, 12, 1),
            (64, 76, 1, 3, 12, 1),
            (64, 88, 1, 3, 12, 1),
            (64, 88, 1, 3, 16, 1),
        ];
        for (i, w) in want.iter().enumerate() {
            let s = at(i);
            let got = (
                s.panel_w(Panel::Small),
                s.panel_w(Panel::Settings),
                s.menu_gap(),
                s.read_box(),
                s.act_h(),
                s.act_pad(),
            );
            assert_eq!(got, *w, "{}x{}", s.cols, s.rows);
        }
    }

    #[test]
    fn panel_height_and_place() {
        assert_eq!(at(0).panel_h(40), 13);
        assert_eq!(at(0).panel_y(13), 1);
        assert_eq!(at(0).panel_y(5), 1);
        assert_eq!(at(3).panel_h(40), 22);
        assert_eq!(at(3).panel_y(22), 1);
        assert_eq!(at(3).panel_y(10), 7);
        assert_eq!(at(4).panel_h(10), 10);
        assert_eq!(at(4).panel_y(10), 13);
        assert_eq!(at(5).panel_y(48), 1);
        assert_eq!(at(1).panel_y(18), 1);
    }

    #[test]
    fn panels_grow_to_their_longest_row_and_stop() {
        let s = at(5);
        assert_eq!(s.panel_grown(Panel::Small, 10), 64);
        assert_eq!(s.panel_grown(Panel::Small, 80), 88);
        assert_eq!(s.panel_grown(Panel::Small, 400), 120);
        assert_eq!(at(1).panel_grown(Panel::Small, 400), 76);
        assert_eq!(at(0).panel_grown(Panel::Small, 400), 56);
        assert_eq!(s.panel_w(Panel::List), 70);
        assert_eq!(s.panel_w(Panel::WideList), 76);
    }

    #[test]
    fn logo_steps_by_size() {
        // prompt of 5 rows: area 80x20 -> 20 rows: small needs 13, big needs 18
        assert_eq!(Size::of(80, 20).logo(5), Logo::Big);
        assert_eq!(Size::of(80, 18).logo(5), Logo::Big);
        assert_eq!(Size::of(80, 17).logo(5), Logo::Small);
        assert_eq!(Size::of(80, 14).logo(5), Logo::Small);
        assert_eq!(Size::of(80, 13).logo(5), Logo::Small);
        assert_eq!(Size::of(80, 12).logo(5), Logo::Hidden);
        // 24 rows have an area of 22
        assert_eq!(Size::of(80, 24).logo(9), Logo::Big);
        assert_eq!(Size::of(80, 24).logo(10), Logo::Small);
        assert_eq!(Size::of(80, 24).logo(14), Logo::Small);
        assert_eq!(Size::of(80, 24).logo(15), Logo::Hidden);
        // the area is 42 columns: no big logo
        assert_eq!(Size::of(44, 50).logo(5), Logo::Small);
        assert_eq!(Size::of(46, 50).logo(5), Logo::Big);
        assert_eq!((Logo::Big.rows(), Logo::Big.gap(), Logo::Big.below()), (7, 2, 2));
        assert_eq!((Logo::Small.rows(), Logo::Small.gap(), Logo::Small.below()), (4, 1, 1));
        assert_eq!((Logo::Hidden.rows(), Logo::Hidden.gap(), Logo::Hidden.below()), (0, 0, 1));
    }

    #[test]
    fn value_column_by_text_width() {
        assert_eq!(value_w(56, 40), 18);
        assert_eq!(value_w(76, 3), 18);
        assert_eq!(value_w(48, 10), 22);
        assert_eq!(value_w(48, 30), 15);
        assert_eq!(value_w(48, 44), 12);
        assert_eq!(value_w(10, 0), 12);
        assert_eq!(value_w(0, 0), 12);
    }

    #[test]
    fn slash_label_and_work_hint() {
        assert_eq!(slash_label(5), 17);
        assert_eq!(slash_label(14), 17);
        assert_eq!(slash_label(20), 23);
        assert_eq!(work_hint_at(80, 30, 14), Some(63));
        assert_eq!(work_hint_at(40, 30, 14), None);
        assert_eq!(work_hint_at(10, 0, 14), None);
        assert_eq!(work_hint_at(80, 63, 14), None);
        assert_eq!(work_hint_at(80, 62, 14), Some(63));
    }

    #[test]
    fn no_size_panics_or_goes_below_zero() {
        for cols in [0, 1, 3, 4, 5, 44, 300] {
            for rows in [0, 1, 2, 14, 15, 300] {
                let s = Size::of(cols, rows);
                let _ = (s.area_w(), s.area_h(), s.home_w(), s.panel_w(Panel::Settings));
                let _ = (s.panel_h(9), s.panel_y(9), s.act_h(), s.prompt_max(), s.logo(5));
            }
        }
    }
}
