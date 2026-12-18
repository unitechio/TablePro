use crate::sql_syntax::script::ScriptTokenKind;
use crate::sql_syntax::script::script_rules::CompoundRule;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TriggerState {
    Start,
    Normal,
    Explain,
    Create,
    Trigger,
    Semi,
    End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TriggerToken {
    Other,
    Explain,
    Create,
    Temp,
    Trigger,
    End,
}

const ROUTINE_WORDS: [&str; 5] = ["create", "function", "procedure", "or", "replace"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlSqlFrameKind {
    Block,
    Unit,
    Package,
}

/// One PL/SQL block or unit whose `;` are its own. `begun` turns on at its
/// `BEGIN`; before that its declarations hold their `;` too. A package
/// specification's declarations are not units of their own, a package
/// body's are, and a compound trigger's sections are blocks inside it.
#[derive(Debug, Clone, Copy)]
struct PlSqlFrame {
    kind: PlSqlFrameKind,
    begun: bool,
    body: bool,
    compound: bool,
}

#[derive(Debug, Clone, Default)]
struct PlSqlState {
    frames: Vec<PlSqlFrame>,
    depth: u32,
    follows_end: bool,
    follows_compound: bool,
    package_just_opened: bool,
    after_dot: bool,
    /// The statement's first words, while they can still open a created
    /// unit: `CREATE OR REPLACE EDITIONABLE PACKAGE BODY` is the longest.
    opening: Vec<String>,
}

impl PlSqlState {
    fn observe(&mut self, kind: ScriptTokenKind, text: &str) {
        if kind != ScriptTokenKind::Word {
            self.after_dot = text == ".";
            return;
        }
        let after_dot = std::mem::take(&mut self.after_dot);
        let follows_end = std::mem::take(&mut self.follows_end);
        let follows_compound = std::mem::take(&mut self.follows_compound);
        let package_just_opened = std::mem::take(&mut self.package_just_opened);
        if after_dot {
            return;
        }
        let word = text.to_ascii_lowercase();
        if self.frames.is_empty() && self.depth == 0 && self.opening.len() < 6 {
            self.opening.push(word.clone());
            if self.open_created_unit() {
                return;
            }
        }
        match word.as_str() {
            "declare" if self.opening.len() <= 1 || !self.frames.is_empty() => {
                self.frames.push(PlSqlFrame {
                    kind: PlSqlFrameKind::Block,
                    begun: false,
                    body: false,
                    compound: false,
                });
            }
            "begin" if self.opening.len() <= 1 || !self.frames.is_empty() || self.depth > 0 => {
                match self.frames.last_mut() {
                    Some(frame) if !frame.begun && !frame.compound => frame.begun = true,
                    _ => self.depth += 1,
                }
            }
            "procedure" | "function" if self.in_declaration_section() => {
                self.frames.push(PlSqlFrame {
                    kind: PlSqlFrameKind::Unit,
                    begun: false,
                    body: false,
                    compound: false,
                });
            }
            "body" if package_just_opened => {
                if let Some(frame) = self.frames.last_mut() {
                    frame.body = true;
                }
            }
            "compound" => self.follows_compound = true,
            "trigger" if follows_compound => {
                if let Some(frame) = self.frames.last_mut() {
                    frame.compound = true;
                }
            }
            "case" | "loop" | "if" if !follows_end && (!self.frames.is_empty() || self.depth > 0) => {
                self.depth += 1;
            }
            "end" => {
                if self.depth > 0 {
                    self.depth -= 1;
                } else {
                    self.frames.pop();
                }
                self.follows_end = true;
            }
            _ => {}
        }
    }

    /// A nested unit is declared before its enclosing unit's `BEGIN`, or
    /// at a package body's top level. A specification's declarations have
    /// no body, so they open nothing.
    fn in_declaration_section(&self) -> bool {
        match self.frames.last() {
            Some(frame) if frame.kind == PlSqlFrameKind::Package => frame.body,
            Some(frame) => !frame.begun,
            None => false,
        }
    }

    /// Whether the opening words now name a created unit, and open it.
    fn open_created_unit(&mut self) -> bool {
        let words: Vec<&str> = self.opening.iter().map(String::as_str).collect();
        let rest = match words.as_slice() {
            ["create", rest @ ..] => rest,
            _ => return false,
        };
        let rest = match rest {
            ["or", "replace", rest @ ..] => rest,
            rest => rest,
        };
        let rest = match rest {
            ["editionable" | "noneditionable", rest @ ..] => rest,
            rest => rest,
        };
        let kind = match rest {
            ["procedure" | "function" | "trigger"] => PlSqlFrameKind::Unit,
            ["package"] => PlSqlFrameKind::Package,
            ["type", "body"] => PlSqlFrameKind::Package,
            _ => return false,
        };
        self.package_just_opened = rest == ["package"];
        self.frames.push(PlSqlFrame {
            kind,
            begun: false,
            body: rest == ["type", "body"],
            compound: false,
        });
        true
    }

    fn semicolon_ends_statement(&self) -> bool {
        self.frames.is_empty() && self.depth == 0
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CompoundTracker {
    rule: CompoundRule,
    parens_hold_semicolons: bool,
    paren_depth: u32,
    identifier_count: usize,
    identifiers: [u8; 4],
    begin_depth: u32,
    /// PostgreSQL's only routine body outside a literal is `BEGIN ATOMIC
    /// ... END` (gram.y, `opt_routine_body`), so a `begin` opens one only
    /// in a statement that defines a routine and only when `atomic` is the
    /// next token: `CREATE FUNCTION begin()`, `RETURN begin` and, inside a
    /// body, `SELECT begin atomic FROM t` name things.
    follows_begin: bool,
    trigger: TriggerState,
    batch: BatchState,
    plsql: PlSqlState,
}

/// Where a CQL statement stands with a batch, read as cqlsh's
/// `cql_split_statements` reads it: a piece between two `;` that opens
/// with BEGIN starts a batch, and the batch takes every piece up to one
/// whose last word but one is APPLY.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct BatchState {
    open: bool,
    piece_tokens: usize,
    piece_opens: bool,
    last_apply: bool,
    second_last_apply: bool,
}

impl BatchState {
    fn observe(&mut self, kind: ScriptTokenKind, text: &str) {
        let word = |expected: &str| kind == ScriptTokenKind::Word && text.eq_ignore_ascii_case(expected);
        if self.piece_tokens == 0 {
            self.piece_opens = word("begin");
        }
        self.second_last_apply = self.last_apply;
        self.last_apply = word("apply");
        self.piece_tokens += 1;
    }

    /// The piece ends at a `;`. Whether the statement ends with it.
    fn piece_ends(&mut self) -> bool {
        if self.piece_tokens >= 2 {
            if self.second_last_apply {
                self.open = false;
            } else if self.piece_opens {
                self.open = true;
            }
        }
        *self = Self {
            open: self.open,
            ..Self::default()
        };
        !self.open
    }
}

impl CompoundTracker {
    pub fn new(rule: CompoundRule, parens_hold_semicolons: bool) -> Self {
        Self {
            rule,
            parens_hold_semicolons,
            paren_depth: 0,
            identifier_count: 0,
            identifiers: [0; 4],
            begin_depth: 0,
            follows_begin: false,
            trigger: TriggerState::Start,
            batch: BatchState::default(),
            plsql: PlSqlState::default(),
        }
    }

    pub fn observe(&mut self, kind: ScriptTokenKind, text: &str) {
        match kind {
            ScriptTokenKind::OpenParen => self.paren_depth += 1,
            ScriptTokenKind::CloseParen => self.paren_depth = self.paren_depth.saturating_sub(1),
            _ => {}
        }
        match self.rule {
            CompoundRule::None => {}
            CompoundRule::RoutineBody => match kind {
                ScriptTokenKind::Word => self.observe_routine_word(text),
                _ => self.follows_begin = false,
            },
            CompoundRule::TriggerBody => self.trigger = advance_trigger(self.trigger, classify_trigger(kind, text)),
            CompoundRule::Batch => self.batch.observe(kind, text),
            CompoundRule::PlSqlBody => self.plsql.observe(kind, text),
        }
    }

    pub fn semicolon_ends_statement(&mut self) -> bool {
        let ends = match self.rule {
            CompoundRule::None => !(self.parens_hold_semicolons && self.paren_depth > 0),
            CompoundRule::RoutineBody => {
                !(self.parens_hold_semicolons && self.paren_depth > 0) && self.begin_depth == 0
            }
            CompoundRule::TriggerBody => !matches!(self.trigger, TriggerState::Trigger | TriggerState::Semi),
            CompoundRule::Batch => self.batch.piece_ends(),
            CompoundRule::PlSqlBody => self.plsql.semicolon_ends_statement(),
        };
        if ends {
            self.reset();
        } else if self.rule == CompoundRule::TriggerBody {
            self.trigger = TriggerState::Semi;
        } else if self.begin_depth > 0 {
            self.start_body_statement();
        }
        self.follows_begin = false;
        ends
    }

    pub fn reset(&mut self) {
        *self = Self::new(self.rule, self.parens_hold_semicolons);
    }

    fn observe_routine_word(&mut self, word: &str) {
        let is_routine_word = ROUTINE_WORDS.iter().any(|known| word.eq_ignore_ascii_case(known));
        if is_routine_word && let Some(slot) = self.identifiers.get_mut(self.identifier_count) {
            *slot = word.as_bytes().first().map_or(0, u8::to_ascii_lowercase);
        }
        self.identifier_count += 1;

        let [first, second, third, fourth] = self.identifiers;
        let creates_routine = first == b'c'
            && (second == b'f'
                || second == b'p'
                || (second == b'o' && third == b'r' && (fourth == b'f' || fourth == b'p')));
        let follows_begin = std::mem::take(&mut self.follows_begin);
        if self.paren_depth != 0 || (self.begin_depth == 0 && !creates_routine) {
            return;
        }
        if word.eq_ignore_ascii_case("begin") {
            self.follows_begin = creates_routine;
        } else if word.eq_ignore_ascii_case("atomic") {
            if follows_begin {
                self.begin_depth += 1;
                self.start_body_statement();
            }
        } else if word.eq_ignore_ascii_case("case") {
            if self.begin_depth >= 1 {
                self.begin_depth += 1;
            }
        } else if word.eq_ignore_ascii_case("end") {
            self.begin_depth = self.begin_depth.saturating_sub(1);
        }
    }

    /// A statement inside the body starts, and its own words decide
    /// whether it defines a routine.
    fn start_body_statement(&mut self) {
        self.identifier_count = 0;
        self.identifiers = [0; 4];
    }
}

fn classify_trigger(kind: ScriptTokenKind, text: &str) -> TriggerToken {
    if kind != ScriptTokenKind::Word {
        return TriggerToken::Other;
    }
    if text.eq_ignore_ascii_case("create") {
        TriggerToken::Create
    } else if text.eq_ignore_ascii_case("trigger") {
        TriggerToken::Trigger
    } else if text.eq_ignore_ascii_case("temp") || text.eq_ignore_ascii_case("temporary") {
        TriggerToken::Temp
    } else if text.eq_ignore_ascii_case("end") {
        TriggerToken::End
    } else if text.eq_ignore_ascii_case("explain") {
        TriggerToken::Explain
    } else {
        TriggerToken::Other
    }
}

fn advance_trigger(state: TriggerState, token: TriggerToken) -> TriggerState {
    match (state, token) {
        (TriggerState::Start, TriggerToken::Explain) => TriggerState::Explain,
        (TriggerState::Start | TriggerState::Explain, TriggerToken::Create) => TriggerState::Create,
        (TriggerState::Explain, TriggerToken::Other) => TriggerState::Explain,
        (TriggerState::Create, TriggerToken::Temp) => TriggerState::Create,
        (TriggerState::Create, TriggerToken::Trigger) => TriggerState::Trigger,
        (TriggerState::Semi, TriggerToken::End) => TriggerState::End,
        (TriggerState::Trigger | TriggerState::Semi | TriggerState::End, _) => TriggerState::Trigger,
        _ => TriggerState::Normal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(tracker: &mut CompoundTracker, words: &[&str]) {
        for word in words {
            let kind = match *word {
                "(" => ScriptTokenKind::OpenParen,
                ")" => ScriptTokenKind::CloseParen,
                _ => ScriptTokenKind::Word,
            };
            tracker.observe(kind, word);
        }
    }

    #[test]
    fn routine_begin_holds_semicolons_until_end() {
        let mut tracker = CompoundTracker::new(CompoundRule::RoutineBody, true);
        feed(
            &mut tracker,
            &[
                "CREATE", "OR", "REPLACE", "FUNCTION", "f", "(", ")", "BEGIN", "ATOMIC", "SELECT",
            ],
        );
        assert!(!tracker.semicolon_ends_statement());
        feed(&mut tracker, &["END"]);
        assert!(tracker.semicolon_ends_statement());
    }

    #[test]
    fn a_begin_before_anything_but_atomic_is_a_name() {
        let mut tracker = CompoundTracker::new(CompoundRule::RoutineBody, true);
        feed(
            &mut tracker,
            &[
                "CREATE", "FUNCTION", "begin", "(", ")", "RETURNS", "int", "RETURN", "begin",
            ],
        );
        assert!(tracker.semicolon_ends_statement());
    }

    #[test]
    fn transaction_begin_is_not_counted() {
        let mut tracker = CompoundTracker::new(CompoundRule::RoutineBody, true);
        feed(&mut tracker, &["BEGIN"]);
        assert!(tracker.semicolon_ends_statement());
    }

    #[test]
    fn a_batch_holds_semicolons_until_apply_batch() {
        let mut tracker = CompoundTracker::new(CompoundRule::Batch, false);
        feed(&mut tracker, &["BEGIN", "UNLOGGED", "BATCH", "INSERT", "INTO", "t"]);
        assert!(!tracker.semicolon_ends_statement());
        feed(&mut tracker, &["UPDATE", "t", "SET"]);
        assert!(!tracker.semicolon_ends_statement());
        feed(&mut tracker, &["APPLY", "BATCH"]);
        assert!(tracker.semicolon_ends_statement());
        feed(&mut tracker, &["SELECT", "x"]);
        assert!(tracker.semicolon_ends_statement());
    }

    #[test]
    fn a_lone_begin_is_not_a_batch() {
        let mut tracker = CompoundTracker::new(CompoundRule::Batch, false);
        feed(&mut tracker, &["BEGIN"]);
        assert!(tracker.semicolon_ends_statement(), "cqlsh needs two words before the ;");
        feed(&mut tracker, &["BEGIN", "BATCH", "APPLY", "BATCH"]);
        assert!(tracker.semicolon_ends_statement(), "an empty batch is one statement");
    }

    #[test]
    fn a_plsql_block_holds_its_semicolons_until_end() {
        let mut tracker = CompoundTracker::new(CompoundRule::PlSqlBody, false);
        feed(&mut tracker, &["DECLARE", "x", "NUMBER"]);
        assert!(!tracker.semicolon_ends_statement());
        feed(&mut tracker, &["BEGIN", "x", "IF", "x", "THEN", "x"]);
        assert!(!tracker.semicolon_ends_statement());
        feed(&mut tracker, &["END", "IF"]);
        assert!(!tracker.semicolon_ends_statement());
        feed(&mut tracker, &["END"]);
        assert!(tracker.semicolon_ends_statement());
    }

    #[test]
    fn a_created_package_holds_its_units_until_its_own_end() {
        let mut tracker = CompoundTracker::new(CompoundRule::PlSqlBody, false);
        feed(
            &mut tracker,
            &[
                "CREATE",
                "OR",
                "REPLACE",
                "PACKAGE",
                "BODY",
                "p",
                "AS",
                "PROCEDURE",
                "a",
                "IS",
                "BEGIN",
                "x",
            ],
        );
        assert!(!tracker.semicolon_ends_statement());
        feed(&mut tracker, &["END", "a"]);
        assert!(!tracker.semicolon_ends_statement(), "the package is still open");
        feed(&mut tracker, &["END", "p"]);
        assert!(tracker.semicolon_ends_statement());
    }

    #[test]
    fn a_package_specification_declaration_opens_no_unit() {
        let mut tracker = CompoundTracker::new(CompoundRule::PlSqlBody, false);
        feed(&mut tracker, &["CREATE", "PACKAGE", "p", "AS", "PROCEDURE", "a"]);
        assert!(!tracker.semicolon_ends_statement());
        feed(&mut tracker, &["END", "p"]);
        assert!(tracker.semicolon_ends_statement());
    }

    #[test]
    fn trigger_body_ends_at_semicolon_end_semicolon() {
        let mut tracker = CompoundTracker::new(CompoundRule::TriggerBody, false);
        feed(&mut tracker, &["CREATE", "TEMP", "TRIGGER", "t", "BEGIN", "SELECT"]);
        assert!(!tracker.semicolon_ends_statement());
        feed(&mut tracker, &["END"]);
        assert!(tracker.semicolon_ends_statement());
    }
}
