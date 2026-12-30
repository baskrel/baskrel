//! Bounded, linear-time Thompson-NFA / PikeVM regular expression engine.
//!
//! Avoids backtracking ReDoS by enforcing strict pattern, state, capture,
//! nesting, input, and execution-step limits with zero external regex crates.

use crate::Error;

pub const MAX_PATTERN_LEN: usize = 256;
pub const MAX_STATES: usize = 256;
pub const MAX_INPUT_LEN: usize = 2048;
pub const MAX_CAPTURES: usize = 9;
pub const MAX_NESTING: usize = 16;
pub const MAX_STEPS: usize = 65_536;

const SLOT_LEN: usize = (MAX_CAPTURES + 1) * 2;
type Slots = [Option<usize>; SLOT_LEN];

#[derive(Debug, Clone, PartialEq, Eq)]
enum ClassItem {
    Single(char),
    Range(char, char),
    Digit,
    Word,
    Space,
}

impl ClassItem {
    fn matches(&self, ch: char) -> bool {
        match *self {
            Self::Single(c) => ch == c,
            Self::Range(start, end) => (start..=end).contains(&ch),
            Self::Digit => ch.is_ascii_digit(),
            Self::Word => ch.is_ascii_alphanumeric() || ch == '_',
            Self::Space => ch.is_whitespace(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Matcher {
    Any,
    Exact(char),
    Digit,
    Word,
    Space,
    Class {
        negated: bool,
        items: Vec<ClassItem>,
    },
}

impl Matcher {
    fn matches(&self, ch: char) -> bool {
        match self {
            Self::Any => ch != '\n',
            Self::Exact(c) => ch == *c,
            Self::Digit => ch.is_ascii_digit(),
            Self::Word => ch.is_ascii_alphanumeric() || ch == '_',
            Self::Space => ch.is_whitespace(),
            Self::Class { negated, items } => {
                let hit = items.iter().any(|item| item.matches(ch));
                if *negated { !hit } else { hit }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Inst {
    Match,
    Char(Matcher),
    Split(usize, usize),
    Save(usize),
    AssertStart,
    AssertEnd,
    Jmp(usize),
}

#[derive(Debug, Clone)]
struct Thread {
    pc: usize,
    slots: Slots,
}

/// A compiled, bounded linear-time regular expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeRegex {
    insts: Vec<Inst>,
    capture_count: usize,
}

impl SafeRegex {
    /// Compile a bounded regex pattern without backtracking features.
    pub fn compile(pattern: &str) -> Result<Self, Error> {
        if pattern.len() > MAX_PATTERN_LEN {
            return Err(Error::Regex);
        }
        let mut parser = Parser::new(pattern);
        let ast = parser.parse_pattern()?;
        let capture_count = parser.capture_count;
        let mut compiler = Compiler { insts: Vec::new() };
        compiler.push(Inst::Save(0))?;
        compiler.emit(&ast)?;
        compiler.push(Inst::Save(1))?;
        compiler.push(Inst::Match)?;
        Ok(Self {
            insts: compiler.insts,
            capture_count,
        })
    }

    /// Return whether `input` matches anywhere (subject to `^`/`$` anchors).
    pub fn is_match(&self, input: &str) -> Result<bool, Error> {
        Ok(self.run(input)?.is_some())
    }

    /// Return capture slices `[whole, group1, ..., groupN]` for the first match.
    pub fn captures<'a>(&self, input: &'a str) -> Result<Option<Vec<Option<&'a str>>>, Error> {
        let Some(slots) = self.run(input)? else {
            return Ok(None);
        };
        let mut out = Vec::with_capacity(self.capture_count + 1);
        for group in 0..=self.capture_count {
            let slice = match (slots[group * 2], slots[group * 2 + 1]) {
                (Some(start), Some(end)) if start <= end && end <= input.len() => {
                    Some(&input[start..end])
                }
                _ => None,
            };
            out.push(slice);
        }
        Ok(Some(out))
    }

    /// Validate a replacement template against this pattern's capture count.
    pub(crate) fn validate_replacement(&self, replacement: &str) -> Result<(), Error> {
        if replacement.len() > MAX_INPUT_LEN {
            return Err(Error::Regex);
        }
        let mut chars = replacement.chars();
        while let Some(ch) = chars.next() {
            if ch == '$' {
                match chars.next() {
                    Some('$') => {}
                    Some(d @ '0'..='9') => {
                        let idx = usize::from(d as u8 - b'0');
                        if idx > self.capture_count {
                            return Err(Error::Regex);
                        }
                    }
                    _ => return Err(Error::Regex),
                }
            }
        }
        Ok(())
    }

    /// Substitute `$0`..`$9` and `$$` on the first match, enforcing `MAX_INPUT_LEN`.
    pub fn substitute(&self, input: &str, replacement: &str) -> Result<Option<String>, Error> {
        self.validate_replacement(replacement)?;
        let Some(caps) = self.captures(input)? else {
            return Ok(None);
        };
        let mut out = String::new();
        let mut chars = replacement.chars();
        while let Some(ch) = chars.next() {
            if ch == '$' {
                match chars.next() {
                    Some('$') => push_bounded(&mut out, "$")?,
                    Some(d @ '0'..='9') => {
                        let idx = usize::from(d as u8 - b'0');
                        if let Some(Some(val)) = caps.get(idx) {
                            push_bounded(&mut out, val)?;
                        }
                    }
                    _ => return Err(Error::Regex),
                }
            } else {
                let mut buf = [0u8; 4];
                push_bounded(&mut out, ch.encode_utf8(&mut buf))?;
            }
        }
        Ok(Some(out))
    }

    fn run(&self, input: &str) -> Result<Option<Slots>, Error> {
        if input.len() > MAX_INPUT_LEN {
            return Err(Error::Regex);
        }
        let empty_slots: Slots = [None; SLOT_LEN];
        let mut clist: Vec<Thread> = Vec::with_capacity(self.insts.len());
        let mut nlist: Vec<Thread> = Vec::with_capacity(self.insts.len());
        let mut visited: Vec<u32> = vec![0; self.insts.len()];
        let mut stack: Vec<(usize, Slots)> = Vec::with_capacity(self.insts.len() * 2);
        let mut stamp: u32 = 1;
        let mut steps: usize = 0;
        let mut matched: Option<Slots> = None;

        self.add_thread(
            &mut clist,
            0,
            empty_slots,
            0,
            input.len(),
            &mut visited,
            stamp,
            &mut steps,
            &mut stack,
        )?;

        let boundaries = input
            .char_indices()
            .map(|(i, c)| (i, Some(c)))
            .chain(std::iter::once((input.len(), None)));

        for (byte_pos, next_char) in boundaries {
            if clist.is_empty() && matched.is_some() {
                break;
            }
            stamp += 1;
            for thread in clist.drain(..) {
                steps += 1;
                if steps > MAX_STEPS {
                    return Err(Error::Regex);
                }
                match &self.insts[thread.pc] {
                    Inst::Match => {
                        matched = Some(thread.slots);
                        break;
                    }
                    Inst::Char(matcher) => {
                        if let Some(ch) = next_char
                            && matcher.matches(ch)
                        {
                            self.add_thread(
                                &mut nlist,
                                thread.pc + 1,
                                thread.slots,
                                byte_pos + ch.len_utf8(),
                                input.len(),
                                &mut visited,
                                stamp,
                                &mut steps,
                                &mut stack,
                            )?;
                        }
                    }
                    Inst::Split(..)
                    | Inst::Save(_)
                    | Inst::AssertStart
                    | Inst::AssertEnd
                    | Inst::Jmp(_) => {}
                }
            }
            clist.clear();
            if matched.is_none()
                && let Some(ch) = next_char
            {
                self.add_thread(
                    &mut nlist,
                    0,
                    empty_slots,
                    byte_pos + ch.len_utf8(),
                    input.len(),
                    &mut visited,
                    stamp,
                    &mut steps,
                    &mut stack,
                )?;
            }
            std::mem::swap(&mut clist, &mut nlist);
        }

        Ok(matched)
    }

    #[allow(clippy::too_many_arguments)]
    fn add_thread(
        &self,
        out: &mut Vec<Thread>,
        start_pc: usize,
        start_slots: Slots,
        byte_pos: usize,
        input_len: usize,
        visited: &mut [u32],
        stamp: u32,
        steps: &mut usize,
        stack: &mut Vec<(usize, Slots)>,
    ) -> Result<(), Error> {
        stack.push((start_pc, start_slots));
        while let Some((pc, mut slots)) = stack.pop() {
            if visited[pc] == stamp {
                continue;
            }
            visited[pc] = stamp;
            *steps += 1;
            if *steps > MAX_STEPS {
                return Err(Error::Regex);
            }
            match self.insts[pc] {
                Inst::Jmp(target) => stack.push((target, slots)),
                Inst::Split(a, b) => {
                    stack.push((b, slots));
                    stack.push((a, slots));
                }
                Inst::Save(slot) => {
                    slots[slot] = Some(byte_pos);
                    stack.push((pc + 1, slots));
                }
                Inst::AssertStart => {
                    if byte_pos == 0 {
                        stack.push((pc + 1, slots));
                    }
                }
                Inst::AssertEnd => {
                    if byte_pos == input_len {
                        stack.push((pc + 1, slots));
                    }
                }
                Inst::Char(_) | Inst::Match => out.push(Thread { pc, slots }),
            }
        }
        Ok(())
    }
}

fn push_bounded(out: &mut String, part: &str) -> Result<(), Error> {
    if out.len().saturating_add(part.len()) > MAX_INPUT_LEN {
        return Err(Error::Regex);
    }
    out.push_str(part);
    Ok(())
}

#[derive(Debug)]
enum Ast {
    Empty,
    Char(Matcher),
    AssertStart,
    AssertEnd,
    Concat(Vec<Ast>),
    Alt(Vec<Ast>),
    Group {
        capture: Option<usize>,
        inner: Box<Ast>,
    },
    ZeroOrOne(Box<Ast>),
    ZeroOrMore(Box<Ast>),
    OneOrMore(Box<Ast>),
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
    nesting: usize,
    capture_count: usize,
}

impl Parser {
    fn new(pattern: &str) -> Self {
        Self {
            chars: pattern.chars().collect(),
            pos: 0,
            nesting: 0,
            capture_count: 0,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += 1;
        Some(ch)
    }

    fn parse_pattern(&mut self) -> Result<Ast, Error> {
        let ast = self.parse_alt()?;
        if self.pos != self.chars.len() {
            return Err(Error::Regex);
        }
        Ok(ast)
    }

    fn parse_alt(&mut self) -> Result<Ast, Error> {
        let mut branches = vec![self.parse_concat()?];
        while self.peek() == Some('|') {
            self.pos += 1;
            branches.push(self.parse_concat()?);
        }
        if branches.len() == 1 {
            Ok(branches.pop().unwrap())
        } else {
            Ok(Ast::Alt(branches))
        }
    }

    fn parse_concat(&mut self) -> Result<Ast, Error> {
        let mut nodes = Vec::new();
        while let Some(ch) = self.peek() {
            if matches!(ch, '|' | ')') {
                break;
            }
            nodes.push(self.parse_quantified()?);
        }
        match nodes.len() {
            0 => Ok(Ast::Empty),
            1 => Ok(nodes.pop().unwrap()),
            _ => Ok(Ast::Concat(nodes)),
        }
    }

    fn parse_quantified(&mut self) -> Result<Ast, Error> {
        let atom = self.parse_atom()?;
        let Some(q @ ('*' | '+' | '?')) = self.peek() else {
            return Ok(atom);
        };
        if matches!(atom, Ast::AssertStart | Ast::AssertEnd) {
            return Err(Error::Regex);
        }
        self.pos += 1;
        // Reject stacked quantifiers (including lazy markers not supported here).
        if matches!(self.peek(), Some('*' | '+' | '?')) {
            return Err(Error::Regex);
        }
        let inner = Box::new(atom);
        Ok(match q {
            '*' => Ast::ZeroOrMore(inner),
            '+' => Ast::OneOrMore(inner),
            '?' => Ast::ZeroOrOne(inner),
            _ => unreachable!(),
        })
    }

    fn parse_atom(&mut self) -> Result<Ast, Error> {
        let ch = self.next().ok_or(Error::Regex)?;
        match ch {
            '^' => Ok(Ast::AssertStart),
            '$' => Ok(Ast::AssertEnd),
            '.' => Ok(Ast::Char(Matcher::Any)),
            '(' => self.parse_group(),
            '[' => self.parse_class(),
            '\\' => self.parse_escape(),
            ')' | '|' | '*' | '+' | '?' => Err(Error::Regex),
            literal => Ok(Ast::Char(Matcher::Exact(literal))),
        }
    }

    fn parse_group(&mut self) -> Result<Ast, Error> {
        self.nesting += 1;
        if self.nesting > MAX_NESTING {
            return Err(Error::Regex);
        }
        let capture = if self.peek() == Some('?') {
            self.pos += 1;
            if self.next() != Some(':') {
                return Err(Error::Regex);
            }
            None
        } else {
            self.capture_count += 1;
            if self.capture_count > MAX_CAPTURES {
                return Err(Error::Regex);
            }
            Some(self.capture_count)
        };
        let inner = self.parse_alt()?;
        if self.next() != Some(')') {
            return Err(Error::Regex);
        }
        self.nesting -= 1;
        Ok(Ast::Group {
            capture,
            inner: Box::new(inner),
        })
    }

    fn parse_escape(&mut self) -> Result<Ast, Error> {
        let ch = self.next().ok_or(Error::Regex)?;
        let matcher = match ch {
            '.' | '/' | '^' | '$' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '|' | '\\' => {
                Matcher::Exact(ch)
            }
            'd' => Matcher::Digit,
            'w' => Matcher::Word,
            's' => Matcher::Space,
            _ => return Err(Error::Regex),
        };
        Ok(Ast::Char(matcher))
    }

    fn parse_class(&mut self) -> Result<Ast, Error> {
        let negated = if self.peek() == Some('^') {
            self.pos += 1;
            true
        } else {
            false
        };
        let mut items = Vec::new();
        while let Some(ch) = self.peek() {
            if ch == ']' {
                self.pos += 1;
                if items.is_empty() {
                    return Err(Error::Regex);
                }
                return Ok(Ast::Char(Matcher::Class { negated, items }));
            }
            let first = self.parse_class_atom()?;
            if self.peek() == Some('-') && self.chars.get(self.pos + 1).copied() != Some(']') {
                self.pos += 1;
                let second = self.parse_class_atom()?;
                match (first, second) {
                    (ClassItem::Single(start), ClassItem::Single(end)) if start <= end => {
                        items.push(ClassItem::Range(start, end));
                    }
                    _ => return Err(Error::Regex),
                }
            } else {
                items.push(first);
            }
        }
        Err(Error::Regex)
    }

    fn parse_class_atom(&mut self) -> Result<ClassItem, Error> {
        let ch = self.next().ok_or(Error::Regex)?;
        if ch != '\\' {
            return Ok(ClassItem::Single(ch));
        }
        let escaped = self.next().ok_or(Error::Regex)?;
        match escaped {
            '.' | '/' | '^' | '$' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '|' | '\\' | '-' => {
                Ok(ClassItem::Single(escaped))
            }
            'd' => Ok(ClassItem::Digit),
            'w' => Ok(ClassItem::Word),
            's' => Ok(ClassItem::Space),
            _ => Err(Error::Regex),
        }
    }
}

struct Compiler {
    insts: Vec<Inst>,
}

impl Compiler {
    fn push(&mut self, inst: Inst) -> Result<usize, Error> {
        if self.insts.len() >= MAX_STATES {
            return Err(Error::Regex);
        }
        let pc = self.insts.len();
        self.insts.push(inst);
        Ok(pc)
    }

    fn emit(&mut self, ast: &Ast) -> Result<(), Error> {
        match ast {
            Ast::Empty => Ok(()),
            Ast::Char(matcher) => {
                self.push(Inst::Char(matcher.clone()))?;
                Ok(())
            }
            Ast::AssertStart => {
                self.push(Inst::AssertStart)?;
                Ok(())
            }
            Ast::AssertEnd => {
                self.push(Inst::AssertEnd)?;
                Ok(())
            }
            Ast::Concat(nodes) => {
                for node in nodes {
                    self.emit(node)?;
                }
                Ok(())
            }
            Ast::Alt(branches) => self.emit_alt(branches),
            Ast::Group { capture, inner } => {
                if let Some(idx) = capture {
                    self.push(Inst::Save(idx * 2))?;
                    self.emit(inner)?;
                    self.push(Inst::Save(idx * 2 + 1))?;
                    Ok(())
                } else {
                    self.emit(inner)
                }
            }
            Ast::ZeroOrOne(inner) => {
                let split_pc = self.push(Inst::Split(0, 0))?;
                let body_start = self.insts.len();
                self.emit(inner)?;
                let end = self.insts.len();
                self.insts[split_pc] = Inst::Split(body_start, end);
                Ok(())
            }
            Ast::ZeroOrMore(inner) => {
                let split_pc = self.push(Inst::Split(0, 0))?;
                let body_start = self.insts.len();
                self.emit(inner)?;
                self.push(Inst::Jmp(split_pc))?;
                let end = self.insts.len();
                self.insts[split_pc] = Inst::Split(body_start, end);
                Ok(())
            }
            Ast::OneOrMore(inner) => {
                let body_start = self.insts.len();
                self.emit(inner)?;
                let split_pc = self.push(Inst::Split(body_start, 0))?;
                let end = self.insts.len();
                self.insts[split_pc] = Inst::Split(body_start, end);
                Ok(())
            }
        }
    }

    fn emit_alt(&mut self, branches: &[Ast]) -> Result<(), Error> {
        let Some((first, rest)) = branches.split_first() else {
            return Ok(());
        };
        if rest.is_empty() {
            return self.emit(first);
        }
        let split_pc = self.push(Inst::Split(0, 0))?;
        let left_start = self.insts.len();
        self.emit(first)?;
        let jmp_pc = self.push(Inst::Jmp(0))?;
        let right_start = self.insts.len();
        self.emit_alt(rest)?;
        let end = self.insts.len();
        self.insts[split_pc] = Inst::Split(left_start, right_start);
        self.insts[jmp_pc] = Inst::Jmp(end);
        Ok(())
    }
}
