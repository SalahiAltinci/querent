//! Which options make values fit that don't fit now.
//!
//! An option is only named when the whole file has been read with it. A single value says too
//! little: `12,5o` in a file full of `0.01` is a typo, and `1.234` can be two numbers.

use std::collections::BTreeMap;

use querent_sql::fit::{DayOrder, Fitted, Given, Like, Misfit, Note, Numbers, Reading, Reason};
use unicode_width::UnicodeWidthStr;

use super::{
    Failure,
    columns::Map,
    look::{Key, Kind, Look},
    plan::{Plan, Target},
    rows::{Rows, Value},
};
use crate::terminal::quoted;

/// An option for the next time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Numbers(Numbers),
    Dates(DayOrder),
    Round,
    Null(String),
    True(String),
    False(String),
    NoHeader,
    Map(Map),
    /// The value is a guess that fits most files, and a person can know better.
    Century,
    /// This needs a value that only a person knows.
    Zone,
}

/// The first of the hundred years that two digits mean, if nobody has said it. So does `fit` for the
/// types of a new table.
pub const CENTURY: i64 = 1950;

impl Change {
    /// As it is typed. Nothing for an option that has to go.
    pub fn words(&self) -> Vec<String> {
        let words: &[&str] = match self {
            Self::Numbers(Numbers::Point) => &[],
            Self::Numbers(Numbers::DecimalComma) => &["--decimal-comma"],
            Self::Numbers(Numbers::ThousandsComma) => &["--thousands-comma"],
            Self::Dates(DayOrder::DayFirst) => &["--dates", "day-first"],
            Self::Dates(DayOrder::MonthFirst) => &["--dates", "month-first"],
            Self::Round => &["--round"],
            Self::Null(text) => &["--null", text],
            Self::True(word) => &["--true", word],
            Self::False(word) => &["--false", word],
            Self::NoHeader => &["--no-header"],
            Self::Map(map) => {
                let column = map.column.as_deref().unwrap_or_default();
                return vec!["--map".to_owned(), format!("{}={column}", map.name)];
            }
            Self::Century => {
                return vec!["--century-from".to_owned(), CENTURY.to_string()];
            }
            // No program takes this, so nobody can run it as it is by mistake.
            Self::Zone => &["--time-zone", "ZONE"],
        };
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    /// What can't stand next to it.
    fn replaces(&self) -> &'static [&'static str] {
        match self {
            Self::Numbers(_) => &["--decimal-comma", "--thousands-comma"],
            Self::Dates(_) => &["--dates"],
            _ => &[],
        }
    }

    /// Whether only the other one counts when both were said.
    pub fn is_replaced_by(&self, other: &Self) -> bool {
        !self.replaces().is_empty() && self.replaces() == other.replaces()
    }

    fn shown(&self) -> String {
        let words: Vec<String> = self.words().iter().map(|word| in_shell(word)).collect();
        words.join(" ")
    }
}

/// `--dates day-first`, or `without --decimal-comma` if that has been said.
fn listed(changes: &[Change], given: Numbers) -> String {
    let shown = changes.iter().map(|change| match change {
        Change::Numbers(Numbers::Point) => {
            format!("without {}", Change::Numbers(given).shown())
        }
        change => change.shown(),
    });
    let shown: Vec<String> = shown.collect();
    shown.join(" ")
}

/// The same as a part of a sentence: `with --round`.
pub fn in_words(changes: &[Change], given: Numbers) -> String {
    let (gone, with): (Vec<Change>, Vec<Change>) = changes
        .iter()
        .cloned()
        .partition(|change| *change == Change::Numbers(Numbers::Point));
    let mut parts = Vec::new();
    if !gone.is_empty() {
        parts.push(listed(&gone, given));
    }
    if !with.is_empty() {
        parts.push(format!("with {}", listed(&with, given)));
    }
    parts.join(", ")
}

/// A word as it has to be typed in a shell.
pub fn in_shell(word: &str) -> String {
    let is_plain = |c: char| c.is_alphanumeric() || "_./:+,@%=-".contains(c);
    if !word.is_empty() && word.chars().all(is_plain) && !word.starts_with('=') {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// The options that take a value, which stays in the same line.
const WITH_VALUE: [&str; 11] = [
    "--map",
    "--format",
    "--separator",
    "--encoding",
    "--dates",
    "--century-from",
    "--time-zone",
    "--null",
    "--true",
    "--false",
    "--skip",
];

/// The command that was typed, with these options too. It is broken into lines as a shell takes
/// them.
pub fn command(typed: &[String], changes: &[Change], width: usize) -> String {
    let gone: Vec<&str> = changes
        .iter()
        .flat_map(|change| change.replaces())
        .copied()
        .collect();
    let mut parts: Vec<String> = vec!["querent".to_owned()];
    let mut words = typed.iter().peekable();
    while let Some(word) = words.next() {
        let name = word.split_once('=').map_or(&**word, |(name, _)| name);
        let mut part = in_shell(word);
        if WITH_VALUE.contains(&&**word)
            && let Some(value) = words.next()
        {
            part = format!("{part} {}", in_shell(value));
        }
        if !gone.contains(&name) {
            parts.push(part);
        }
    }
    parts.extend(
        changes
            .iter()
            .map(Change::shown)
            .filter(|shown| !shown.is_empty()),
    );
    let mut text = String::from("  ");
    let mut column = text.width();
    for (at, part) in parts.iter().enumerate() {
        // Two more for the ` \` at the end.
        if at > 0 && column + 1 + part.width() + 2 > width {
            text += " \\\n    ";
            column = 4;
        } else if at > 0 {
            text.push(' ');
            column += 1;
        }
        // An option and its value can stand in two lines, if one is too short.
        let both = part
            .split_once(' ')
            .filter(|(option, _)| option.starts_with("--"));
        match both.filter(|_| column + part.width() + 2 > width) {
            Some((option, value)) => {
                text += &format!("{option} \\\n      {value}");
                column = 6 + value.width();
            }
            None => {
                text += part;
                column += part.width();
            }
        }
    }
    text
}

#[derive(Debug, Default)]
pub struct Advice {
    /// What helps for certain.
    pub changes: Vec<Change>,
    /// Where only a person can choose, what there is to choose from.
    pub either: Vec<Vec<Vec<Change>>>,
    /// Lines below what doesn't fit in a column of the file.
    pub helps: BTreeMap<usize, Vec<String>>,
    /// With the changes, all values fit.
    pub solves_all: bool,
    /// Some values fit with no option.
    pub leaves_some: bool,
    /// What helps can be wrong, so somebody has to type it.
    pub is_doubtful: bool,
}

impl Advice {
    /// All commands that can be meant.
    pub fn choices(&self) -> Vec<Vec<Change>> {
        let mut choices = vec![self.changes.clone()];
        for either in &self.either {
            choices = choices
                .iter()
                .flat_map(|before| {
                    either.iter().map(move |more| {
                        let mut all = before.clone();
                        for change in more {
                            if !all.contains(change) {
                                all.push(change.clone());
                            }
                        }
                        all
                    })
                })
                .collect();
        }
        choices
    }
}

const NUMBERS: [Numbers; 3] = [
    Numbers::Point,
    Numbers::DecimalComma,
    Numbers::ThousandsComma,
];
const DATES: [Option<DayOrder>; 3] = [None, Some(DayOrder::DayFirst), Some(DayOrder::MonthFirst)];

/// The same column read in one of three ways.
#[derive(Debug, Default, Clone)]
struct Way {
    /// Values that don't fit, and the first.
    bad: u64,
    first_bad: Option<(u64, String)>,
    /// Values that only fit when they lose something.
    cut: u64,
    /// Values that are no numbers when they are read like this.
    unread: u64,
    /// The first number that doesn't fit, although it does in another way: its line, the value, what
    /// it is worth, and what the others make of it.
    beyond: Option<(u64, String, String, [Made; 3])>,
    /// The first value that fits as it is read now, and is another one like this: its line, the
    /// value, and what it means then and now.
    turned: Option<(u64, String, String, String)>,
    /// Which of the ways make something else of some value.
    differs: [bool; 3],
    /// The first value that the way next to it doesn't take.
    proof: Option<(u64, String)>,
}

/// What a way makes of a value, and whether that is less than the file has.
type Made = Option<(String, bool)>;

struct Tally<'p> {
    target: &'p Target,
    like: Like,
    /// Values that don't fit now.
    now: u64,
    ways: [Way; 3],
    needs_zone: bool,
    needs_century: bool,
    /// The first value that more than one way can read, and not in the same sense.
    double: Option<(u64, String, [Made; 3])>,
}

impl Tally<'_> {
    fn name(&self) -> String {
        quoted(&self.target.given_name)
    }
}

/// Which way the columns of one kind are written.
#[derive(Debug, PartialEq, Eq)]
enum Pick {
    /// No way helps.
    Nothing,
    One(usize),
    Either(Vec<usize>),
    /// The first column needs this way, and the second one doesn't fit with it. Their places among
    /// the tallies.
    Torn(usize, usize, usize),
}

fn pick(tallies: &[&Tally], current: usize) -> Pick {
    let mut fits: Vec<usize> = vec![0, 1, 2];
    let mut first = None;
    for (place, tally) in tallies.iter().enumerate() {
        let best = tally.ways.iter().map(|way| way.bad).min().unwrap_or(0);
        let good: Vec<usize> = (0..3).filter(|way| tally.ways[*way].bad == best).collect();
        // The column is written in several ways, or it isn't about the way.
        if best >= tally.now || (best > 0 && good.len() > 1) {
            continue;
        }
        let both: Vec<usize> = fits
            .iter()
            .copied()
            .filter(|way| good.contains(way))
            .collect();
        if both.is_empty() {
            return Pick::Torn(place, first.unwrap_or(place), good[0]);
        }
        first.get_or_insert(place);
        fits = both;
    }
    let Some(first) = first else {
        return Pick::Nothing;
    };
    let broken = |way: usize| {
        tallies
            .iter()
            .position(|tally| tally.ways[way].bad > tally.ways[current].bad)
    };
    // The way of now is the best of those that come to the same.
    fits.sort_by_key(|way| *way != current);
    let mut left: Vec<usize> = Vec::new();
    for way in &fits {
        let is_same = |other: &usize| !tallies.iter().any(|tally| tally.ways[*way].differs[*other]);
        if broken(*way).is_none() && !left.iter().any(is_same) {
            left.push(*way);
        }
    }
    match left[..] {
        [] => Pick::Torn(first, broken(fits[0]).unwrap_or(first), fits[0]),
        [one] => Pick::One(one),
        _ => Pick::Either(left),
    }
}

/// Words for yes and no in the languages of people who send files.
const TRUTHS: [(&str, &str); 19] = [
    ("ja", "nein"),
    ("wahr", "falsch"),
    ("j", "nein"),
    ("evet", "hayır"),
    ("evet", "hayir"),
    ("doğru", "yanlış"),
    ("dogru", "yanlis"),
    ("oui", "non"),
    ("vrai", "faux"),
    ("sí", "no"),
    ("si", "no"),
    ("sì", "no"),
    ("verdadero", "falso"),
    ("vero", "falso"),
    ("sim", "não"),
    ("ja", "nee"),
    ("waar", "onwaar"),
    ("tak", "nie"),
    ("да", "нет"),
];

/// How a column has to be read so that all of its values are numbers or dates that fit.
fn reading_for(like: Like, way: usize, reading: &Reading) -> Reading {
    let mut other = Reading {
        round: true,
        zone: reading.zone.or(Some(0)),
        century_from: reading.century_from.or(Some(CENTURY)),
        ..reading.clone()
    };
    match like {
        Like::Numbers => other.numbers = NUMBERS[way],
        Like::Dates => other.dates = DATES[way],
    }
    other
}

fn made(fitted: Result<Fitted<'_>, Misfit>) -> Result<(String, bool), String> {
    let fitted = fitted.map_err(|misfit| misfit.text)?;
    let is_cut = matches!(fitted.note, Some(Note::Rounded | Note::TimeLost));
    Ok((fitted.text.unwrap_or_default().into_owned(), is_cut))
}

/// The way in which these are read now.
fn current(like: Like, reading: &Reading) -> usize {
    let found = match like {
        Like::Numbers => NUMBERS.iter().position(|way| *way == reading.numbers),
        Like::Dates => DATES.iter().position(|way| *way == reading.dates),
    };
    found.unwrap_or(0)
}

impl Tally<'_> {
    fn add(&mut self, line: u64, value: &str, reading: &Reading, ways: &[Reading; 3]) {
        let field = &self.target.field;
        let given = Given::Text(value);
        let now = field.fit(given, reading);
        self.now += u64::from(now.is_err());
        let all: [Result<(String, bool), String>; 3] =
            std::array::from_fn(|way| made(field.fit(given, &ways[way])));
        for way in 0..3 {
            match &all[way] {
                Ok((_, is_cut)) => {
                    self.ways[way].cut += u64::from(*is_cut);
                    // The other of the two that aren't the usual form.
                    let other = if way == 1 { 2 } else { 1 };
                    if all[other].is_err() && all[0].is_err() {
                        self.ways[way]
                            .proof
                            .get_or_insert_with(|| (line, value.to_owned()));
                    }
                }
                Err(text) => {
                    self.ways[way].bad += 1;
                    self.ways[way]
                        .first_bad
                        .get_or_insert_with(|| (line, text.clone()));
                }
            }
        }
        let text = |way: usize| all[way].as_ref().ok().map(|(text, _)| text);
        for (at, way) in self.ways.iter_mut().enumerate() {
            for (other, differs) in way.differs.iter_mut().enumerate() {
                *differs |= text(at) != text(other);
            }
        }
        if self.like == Like::Numbers {
            for (way, numbers) in NUMBERS.into_iter().enumerate() {
                match numbers.read(value) {
                    None => self.ways[way].unread += 1,
                    Some(number) if all[way].is_err() && all.iter().any(Result::is_ok) => {
                        self.ways[way].beyond.get_or_insert_with(|| {
                            (line, value.to_owned(), number, all.clone().map(Result::ok))
                        });
                    }
                    Some(_) => {}
                }
            }
        }
        if now.is_ok() {
            let current = current(self.like, reading);
            for (at, way) in self.ways.iter_mut().enumerate() {
                if let (Some(now), Some(then)) = (text(current), text(at))
                    && now != then
                    && way.turned.is_none()
                {
                    way.turned = Some((line, value.to_owned(), then.clone(), now.clone()));
                }
            }
            return;
        }
        let mut texts: Vec<&String> = all.iter().flatten().map(|(text, _)| text).collect();
        texts.sort();
        texts.dedup();
        if texts.len() > 1 && self.double.is_none() {
            self.double = Some((line, value.to_owned(), all.clone().map(Result::ok)));
        }
        if self.like == Like::Dates
            && let Some(way) = all.iter().position(Result::is_ok)
        {
            let lacks = |zone, century_from| {
                let reading = Reading {
                    zone,
                    century_from,
                    ..ways[way].clone()
                };
                field.fit(given, &reading).err().map(|misfit| misfit.reason)
            };
            self.needs_zone |= lacks(reading.zone, Some(CENTURY)) == Some(Reason::Zone);
            self.needs_century |= lacks(Some(0), reading.century_from) == Some(Reason::Century);
        }
    }
}

/// What the values of one column say that don't fit now.
struct Watched<'p> {
    target: &'p Target,
    /// Texts that stand for null.
    nulls: Vec<String>,
    /// Words for yes and no.
    truths: Vec<String>,
    /// All that no option can help.
    others: u64,
    tally: Option<Tally<'p>>,
}

/// Reads the file again and finds out what would help.
pub fn advise(
    rows: &mut Rows,
    plan: &Plan,
    look: &Look,
    reading: &Reading,
) -> Result<Advice, Failure> {
    let mut watched: Vec<Watched> = plan
        .targets
        .iter()
        .map(|target| Watched {
            target,
            nulls: Vec::new(),
            truths: Vec::new(),
            others: 0,
            tally: target.field.like().map(|like| Tally {
                target,
                like,
                now: 0,
                ways: Default::default(),
                needs_zone: false,
                needs_century: false,
                double: None,
            }),
        })
        .collect();
    let ways: [[Reading; 3]; 2] = [Like::Numbers, Like::Dates]
        .map(|like| std::array::from_fn(|way| reading_for(like, way, reading)));
    let has_misfits = |(_, kind): &Key| matches!(kind, Kind::Fit(_));
    if look.groups.keys().any(has_misfits) {
        rows.again()?;
        while let Some(record) = rows.next()? {
            for column in &mut watched {
                // In JSON, only texts can mean more than one thing.
                if let Value::Text(value) = &record.values[column.target.from] {
                    column.add(record.line, value, reading, &ways, rows);
                }
            }
        }
    }
    let unit = rows.unit;
    let mut advice = Advice::default();
    // Whether everything in a column fits with the changes.
    let mut solved: BTreeMap<usize, bool> = BTreeMap::new();
    for like in [Like::Numbers, Like::Dates] {
        let tallies = watched.iter().filter_map(|column| column.tally.as_ref());
        let tallies: Vec<&Tally> = tallies.filter(|tally| tally.like == like).collect();
        advice.about(&tallies, like, reading, unit, &mut solved);
    }
    for column in &watched {
        let from = column.target.from;
        let mut is_solved = solved.get(&from).copied().unwrap_or(true) && column.others == 0;
        if !column.truths.is_empty() {
            is_solved &= advice.about_truths(from, &column.truths);
        }
        if !column.nulls.is_empty() {
            let changes: Vec<Change> = column.nulls.iter().cloned().map(Change::Null).collect();
            advice.help(from, &changes, reading.numbers, "");
        }
        solved.insert(from, is_solved);
    }
    for (from, kind) in look.groups.keys() {
        if *kind == Kind::Changed {
            advice.help(*from, &[Change::Round], reading.numbers, "");
        }
    }
    advice.leaves_some = look.has_more_problems
        || !look.groups.keys().all(|(from, kind)| match kind {
            Kind::Changed => true,
            Kind::Fit(_) => solved.get(from).copied().unwrap_or(false),
            Kind::Missing | Kind::Refused | Kind::Nameless => false,
        });
    advice.solves_all = !advice.leaves_some
        && advice.either.is_empty()
        && !advice.changes.is_empty()
        && !advice.is_doubtful
        && !advice.changes.contains(&Change::Zone);
    Ok(advice)
}

impl Watched<'_> {
    fn add(
        &mut self,
        line: u64,
        value: &str,
        reading: &Reading,
        ways: &[[Reading; 3]; 2],
        rows: &Rows,
    ) {
        let field = &self.target.field;
        let is_null = (rows.null_words[self.target.from].contains_key(value)
            || value.starts_with("0000-00-00"))
            && self.target.column.nullable
            && rows.has_nulls();
        if is_null {
            if field.fit(Given::Text(value), reading).is_err() {
                add_word(&mut self.nulls, value);
            }
        } else if let Some(tally) = &mut self.tally {
            let is_truth = |misfit: Misfit| misfit.reason == Reason::Truth;
            if field.fit(Given::Text(value), reading).is_err_and(is_truth) {
                add_word(&mut self.truths, value);
            } else {
                tally.add(
                    line,
                    value,
                    reading,
                    &ways[usize::from(tally.like == Like::Dates)],
                );
            }
        } else if let Err(misfit) = field.fit(Given::Text(value), reading) {
            if misfit.reason == Reason::Truth {
                add_word(&mut self.truths, value);
            } else {
                self.others += 1;
            }
        }
    }
}

fn add_word(words: &mut Vec<String>, word: &str) {
    // Whoever has more than these has another kind of column.
    if words.len() < 10 && !words.iter().any(|known| known == word) {
        words.push(word.to_owned());
    }
}

/// The options for one way of writing.
fn options(like: Like, way: usize, current: usize) -> Vec<Change> {
    if way == current {
        return Vec::new();
    }
    match like {
        Like::Numbers => vec![Change::Numbers(NUMBERS[way])],
        Like::Dates => DATES[way].map(Change::Dates).into_iter().collect(),
    }
}

impl Advice {
    fn line(&mut self, from: usize, line: String) {
        self.helps
            .entry(from)
            .or_default()
            .push(format!("→ {line}"));
    }

    /// Changes that help a column.
    fn help(&mut self, from: usize, changes: &[Change], given: Numbers, more: &str) {
        if !changes.is_empty() {
            self.line(from, format!("{}{more}", listed(changes, given)));
        }
        self.add(changes);
    }

    fn add(&mut self, changes: &[Change]) {
        for change in changes {
            if !self.changes.contains(change) {
                self.changes.push(change.clone());
            }
        }
    }

    fn about(
        &mut self,
        tallies: &[&Tally],
        like: Like,
        reading: &Reading,
        unit: &str,
        solved: &mut BTreeMap<usize, bool>,
    ) {
        let now = current(like, reading);
        let picked = pick(tallies, now);
        let troubled = tallies.iter().filter(|tally| tally.now > 0);
        let round = |way: usize, tally: &Tally| {
            (tally.ways[way].cut > 0 && !reading.round).then_some(Change::Round)
        };
        // What the options do to the columns that don't need them stands below the first one that
        // does.
        let mut is_told = false;
        let mut tell = |advice: &mut Self, from: usize, ways: &[usize]| {
            if !std::mem::replace(&mut is_told, true) {
                for way in ways.iter().filter(|way| **way != now) {
                    if let Some(line) = turned(tallies, *way, now, reading.numbers, unit) {
                        advice.line(from, line);
                    }
                }
            }
        };
        for tally in troubled {
            let from = tally.target.from;
            solved.insert(from, false);
            match &picked {
                Pick::One(way) if tally.ways[*way].bad < tally.now => {
                    let used = &tally.ways[*way];
                    let mut changes = match used.differs[now] {
                        true => options(like, *way, now),
                        // Another column needs it.
                        false => Vec::new(),
                    };
                    changes.extend(round(*way, tally));
                    let more = match (&used.first_bad, &used.proof) {
                        _ if changes.is_empty() => String::new(),
                        (Some((line, text)), _) => match used.bad {
                            1 => format!(" helps all but {unit} {line}: {text}"),
                            bad => format!(
                                " helps all but {} values, such as {unit} {line}: {text}",
                                crate::export::number(bad)
                            ),
                        },
                        (None, Some((line, value))) if like == Like::Dates => {
                            format!(", because `{value}` in {unit} {line} can't mean another day")
                        }
                        _ => String::new(),
                    };
                    match beyond(tallies, tally, *way, now, reading.numbers, unit) {
                        Some(line) if !changes.is_empty() => {
                            self.line(from, line);
                            self.add(&changes);
                            self.is_doubtful = true;
                        }
                        _ => self.help(from, &changes, reading.numbers, &more),
                    }
                    if used.differs[now] {
                        tell(self, from, &[*way]);
                    }
                    solved.insert(from, used.bad == 0);
                }
                Pick::Either(ways) => {
                    self.line(from, choice(tally, ways, now, reading.numbers, unit));
                    tell(self, from, ways);
                    solved.insert(from, ways.iter().all(|way| tally.ways[*way].bad == 0));
                }
                Pick::Torn(one, other, way) => {
                    if std::ptr::eq(tallies[*one], *tally) {
                        let option = options(like, *way, now);
                        let option = match option.is_empty() {
                            true => "as it is".to_owned(),
                            false => in_words(&option, reading.numbers),
                        };
                        self.line(from, torn(tallies[*other], tally, *way, &option, unit));
                    }
                }
                Pick::One(_) | Pick::Nothing => {
                    if let [
                        _,
                        Way {
                            proof: Some(one), ..
                        },
                        Way {
                            proof: Some(other), ..
                        },
                    ] = &tally.ways
                    {
                        self.line(
                            from,
                            format!(
                                "no option reads all of them, because they are written in two \
                                 ways: `{}` in {unit} {}, and `{}` in {unit} {}",
                                one.1, one.0, other.1, other.0
                            ),
                        );
                    }
                }
            }
            if tally.needs_century {
                let more = format!(
                    ", so that {} is {} and {} is {CENTURY}. Another year is possible, such as \
                     1920 for birthdays",
                    (CENTURY - 1) % 100,
                    CENTURY + 99,
                    CENTURY % 100
                );
                self.help(from, &[Change::Century], reading.numbers, &more);
            }
            if tally.needs_zone {
                let more = ", the zone of all times that don't say it, such as +01:00";
                self.help(from, &[Change::Zone], reading.numbers, more);
            }
        }
        if let Pick::Either(ways) = picked {
            let choices = ways.iter().map(|way| {
                let mut changes = options(like, *way, now);
                changes.extend(tallies.iter().find_map(|tally| round(*way, tally)));
                changes
            });
            self.either.push(choices.collect());
        }
    }

    /// Whether all words are known.
    fn about_truths(&mut self, from: usize, words: &[String]) -> bool {
        let mut changes = Vec::new();
        let mut known: Vec<String> = Vec::new();
        for word in words {
            let folded = word.trim().to_lowercase();
            let change = if TRUTHS.iter().any(|(yes, _)| *yes == folded) {
                Change::True(word.trim().to_owned())
            } else if TRUTHS.iter().any(|(_, no)| *no == folded) {
                Change::False(word.trim().to_owned())
            } else {
                let line = "--true and --false say which words stand for them, such as \
                            --true ja --false nein";
                self.line(from, line.to_owned());
                return false;
            };
            // Capitals make no difference.
            if !known.contains(&folded) {
                known.push(folded);
                changes.push(change);
            }
        }
        self.help(from, &changes, Numbers::Point, "");
        true
    }
}

/// `1.234` in line 2 can be 1234 (--decimal-comma) or a rounded 1.23 (--round)
fn choice(tally: &Tally, ways: &[usize], now: usize, given: Numbers, unit: &str) -> String {
    let with = |way: usize, is_cut: bool| {
        let mut changes = options(tally.like, way, now);
        changes.extend(is_cut.then_some(Change::Round));
        listed(&changes, given)
    };
    let Some((line, value, made)) = &tally.double else {
        let shown = ways.iter().map(|way| with(*way, tally.ways[*way].cut > 0));
        let shown: Vec<String> = shown.filter(|shown| !shown.is_empty()).collect();
        return shown.join(" or ");
    };
    let meanings = ways.iter().filter_map(|way| {
        let (text, is_cut) = made[*way].as_ref()?;
        // The time says nothing about the day, and its zone may be made up.
        let text = match tally.like {
            Like::Numbers => text,
            Like::Dates => text.get(..10).unwrap_or(text),
        };
        let rounded = match (is_cut, tally.like) {
            (true, Like::Numbers) => "a rounded ",
            _ => "",
        };
        Some(format!("{rounded}{text} ({})", with(*way, *is_cut)))
    });
    let meanings: Vec<String> = meanings.collect();
    format!(
        "`{value}` in {unit} {line} can be {}",
        meanings.join(" or ")
    )
}

/// with --decimal-comma, `1.234` in "price" means 1234 and not 1.234
///
/// The columns that the way helps aren't among them. They say so themselves.
fn turned(
    tallies: &[&Tally],
    way: usize,
    now: usize,
    given: Numbers,
    unit: &str,
) -> Option<String> {
    let mut found = tallies
        .iter()
        .filter(|tally| tally.ways[way].bad >= tally.now)
        .filter_map(|tally| Some((tally, tally.ways[way].turned.as_ref()?)));
    let (tally, (line, value, then, before)) = found.next()?;
    // The time of a date stays the same.
    let short = |text: &'_ String| match tally.like {
        Like::Numbers => text.clone(),
        Like::Dates => text.get(..10).unwrap_or(text).to_owned(),
    };
    let more = match found.count() {
        0 => String::new(),
        1 => ". The same happens in 1 more column".to_owned(),
        count => format!(". The same happens in {count} more columns"),
    };
    Some(format!(
        "{}, `{value}` in {unit} {line} of {} means {} and not {}{more}",
        in_words(&options(tally.like, way, now), given),
        tally.name(),
        short(then),
        short(before)
    ))
}

/// `1,505` in line 2 can be a rounded 1.51 (--decimal-comma --round), or 1505 (--thousands-comma),
/// which doesn't fit
///
/// Only if all numbers of the file can be meant in the other way too.
fn beyond(
    tallies: &[&Tally],
    tally: &Tally,
    way: usize,
    now: usize,
    given: Numbers,
    unit: &str,
) -> Option<String> {
    (0..3).filter(|other| *other != way).find_map(|other| {
        let (line, value, number, made) = tally.ways[other].beyond.as_ref()?;
        let (text, is_cut) = made[way].as_ref()?;
        let is_read = |tally: &&Tally| tally.ways[other].unread <= tally.ways[way].unread;
        if !is_cut || !tallies.iter().all(is_read) {
            return None;
        }
        let mut changes = options(tally.like, way, now);
        changes.push(Change::Round);
        let option = options(tally.like, other, now);
        let option = match option.is_empty() {
            true => "as it is read now".to_owned(),
            false => listed(&option, given),
        };
        Some(format!(
            "`{value}` in {unit} {line} can be a rounded {text} ({}), or {number} ({option}), \
             which doesn't fit",
            listed(&changes, given)
        ))
    })
}

/// Why the option that helps one column can't be named.
fn torn(other: &Tally, tally: &Tally, way: usize, option: &str, unit: &str) -> String {
    let what = match tally.like {
        Like::Numbers => "numbers",
        Like::Dates => "dates",
    };
    let broken = match &other.ways[way].first_bad {
        Some((line, text)) => format!(
            ". {} has to be read {option}, and then {unit} {line} doesn't fit in {}: {text}",
            tally.name(),
            other.name()
        ),
        None => String::new(),
    };
    format!("no option reads all {what} of this file{broken}")
}

/// Which options would give a column of a new table a better type than a text.
pub fn better(
    rows: &mut Rows,
    reading: &Reading,
) -> Result<Vec<(Change, Vec<querent_sql::fit::Guess>)>, Failure> {
    let mut all = Vec::new();
    for like in [Like::Numbers, Like::Dates] {
        let now = current(like, reading);
        for way in (0..3).filter(|way| *way != now) {
            for change in options(like, way, now) {
                let mut other = reading.clone();
                match like {
                    Like::Numbers => other.numbers = NUMBERS[way],
                    Like::Dates => other.dates = DATES[way],
                }
                all.push((change, other, rows.guesses()));
            }
        }
    }
    rows.again()?;
    while let Some(record) = rows.next()? {
        for (_, other, guesses) in &mut all {
            record.watch(guesses, other);
        }
    }
    rows.again()?;
    Ok(all
        .into_iter()
        .map(|(change, _, guesses)| (change, guesses))
        .collect())
}
