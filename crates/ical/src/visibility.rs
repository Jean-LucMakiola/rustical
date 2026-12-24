//! How a calendar object looks to someone the calendar is shared with.
//!
//! The owner decides per CLASS how much a sharee sees ([`Policy`]); the strictest CLASS of all
//! components of an object decides for the whole object ([`level_of`]). Below [`FULL`] a view
//! keeps only an allowlist of properties ([`view`]), so nothing the list does not name can leak.
use crate::CalendarObject;
use caldata::ContentLineParser;
use caldata::generator::Emitter;
use caldata::parser::{ContentLine, ContentLineParams};
use chrono::{NaiveDateTime, TimeZone};
use std::collections::{BTreeMap, HashSet};
use tracing::warn;

/// The object does not exist for the sharee
pub const HIDDEN: u8 = 0;
/// Time, status and transparency only
pub const BUSY: u8 = 1;
/// [`BUSY`] and the summary
pub const TITLE: u8 = 2;
/// [`TITLE`] and the location
pub const TITLE_LOCATION: u8 = 3;
/// Everything except the alarms of others
pub const FULL: u8 = 4;

/// How objects of a calendar with CLASS:PRIVATE and CLASS:CONFIDENTIAL appear to its sharees
/// (hidden unless its owner sets otherwise). `confidential` is never above `private`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Policy {
    pub private: u8,
    pub confidential: u8,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            private: HIDDEN,
            confidential: HIDDEN,
        }
    }
}

impl Policy {
    /// A policy if the levels are valid: both at most [`FULL`], CONFIDENTIAL not above PRIVATE
    #[must_use]
    pub const fn new(private: u8, confidential: u8) -> Option<Self> {
        if private > FULL || confidential > private {
            return None;
        }
        Some(Self {
            private,
            confidential,
        })
    }
}

/// How much text of alarms is copied to further occurrences, over a whole object: far more than
/// any calendar in use needs
const MAX_COPIED_ALARMS: usize = 1 << 20;

const MAIN_COMPONENTS: [&str; 3] = ["VEVENT", "VTODO", "VJOURNAL"];

/// Properties a view below [`FULL`] keeps on an event or a task, by the lowest level they appear at
const ALLOWED: &[(&str, u8)] = &[
    ("UID", BUSY),
    ("DTSTAMP", BUSY),
    ("CREATED", BUSY),
    ("LAST-MODIFIED", BUSY),
    ("SEQUENCE", BUSY),
    ("DTSTART", BUSY),
    ("DTEND", BUSY),
    ("DURATION", BUSY),
    ("DUE", BUSY),
    ("RRULE", BUSY),
    ("RDATE", BUSY),
    ("EXDATE", BUSY),
    ("EXRULE", BUSY),
    ("RECURRENCE-ID", BUSY),
    ("STATUS", BUSY),
    ("TRANSP", BUSY),
    ("CLASS", BUSY),
    ("SUMMARY", TITLE),
    ("LOCATION", TITLE_LOCATION),
    ("GEO", TITLE_LOCATION),
];

/// Parameters a view below [`FULL`] keeps
const ALLOWED_PARAMS: [&str; 3] = ["TZID", "VALUE", "RANGE"];

/// Properties of the calendar itself a view below [`FULL`] keeps
const ALLOWED_CALENDAR: [&str; 3] = ["VERSION", "PRODID", "CALSCALE"];

/// An iCalendar component as a tree of content lines, in the order of the source
#[derive(Debug, Clone)]
struct Component {
    name: String,
    items: Vec<Item>,
}

#[derive(Debug, Clone)]
enum Item {
    Property(ContentLine),
    Component(Component),
}

impl Item {
    fn emit(&self, output: &mut String) {
        match self {
            // Folded, with the line break
            Self::Property(line) => line
                .generate(output)
                .expect("Formatting to a string is infallible"),
            Self::Component(component) => component.emit(output),
        }
    }

    /// Whether this belongs to the reminders of one person: an alarm, or when Thunderbird's user
    /// dismissed or snoozed it (`X-MOZ-SNOOZE-TIME-<time>` for one occurrence)
    fn is_alarm(&self) -> bool {
        match self {
            Self::Component(component) => component.name == "VALARM",
            Self::Property(line) => {
                line.name == "X-MOZ-LASTACK" || line.name.starts_with("X-MOZ-SNOOZE-TIME")
            }
        }
    }
}

impl Component {
    fn parse(ics: &str) -> Option<Self> {
        let mut stack: Vec<Self> = vec![];
        let mut root = None;
        for line in ContentLineParser::from_slice(ics.as_bytes()) {
            let line = line.ok()?;
            match line.name.as_str() {
                "BEGIN" => stack.push(Self {
                    name: line.value.to_uppercase(),
                    items: vec![],
                }),
                "END" => {
                    let component = stack.pop()?;
                    if component.name != line.value.to_uppercase() {
                        return None;
                    }
                    match stack.last_mut() {
                        Some(parent) => parent.items.push(Item::Component(component)),
                        None if root.is_none() => root = Some(component),
                        None => return None,
                    }
                }
                _ => stack.last_mut()?.items.push(Item::Property(line)),
            }
        }
        if !stack.is_empty() {
            return None;
        }
        root.filter(|root| root.name == "VCALENDAR")
    }

    fn emit(&self, output: &mut String) {
        output.push_str("BEGIN:");
        output.push_str(&self.name);
        output.push_str("\r\n");
        for item in &self.items {
            item.emit(output);
        }
        output.push_str("END:");
        output.push_str(&self.name);
        output.push_str("\r\n");
    }

    fn to_ics(&self) -> String {
        let mut output = String::new();
        self.emit(&mut output);
        output
    }

    fn properties<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a ContentLine> + 'a {
        self.items.iter().filter_map(move |item| match item {
            Item::Property(line) if line.name == name => Some(line),
            _ => None,
        })
    }

    fn main_components(&self) -> impl Iterator<Item = &Self> {
        self.items.iter().filter_map(|item| match item {
            Item::Component(component) if MAIN_COMPONENTS.contains(&component.name.as_str()) => {
                Some(component)
            }
            _ => None,
        })
    }

    fn main_components_mut(&mut self) -> impl Iterator<Item = &mut Self> {
        self.items.iter_mut().filter_map(|item| match item {
            Item::Component(component) if MAIN_COMPONENTS.contains(&component.name.as_str()) => {
                Some(component)
            }
            _ => None,
        })
    }

    /// The occurrence this component stands for, in UTC if its time zone is known: clients
    /// write the same RECURRENCE-ID in different forms
    fn recurrence_id(&self) -> Option<String> {
        let line = self.properties("RECURRENCE-ID").next()?;
        let value = line.value.trim();
        let utc = || {
            let timezone: chrono_tz::Tz = line.params.get_tzid()?.parse().ok()?;
            let local = NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S").ok()?;
            let utc = timezone.from_local_datetime(&local).earliest()?.to_utc();
            Some(utc.format("%Y%m%dT%H%M%SZ").to_string())
        };
        let mut id = utc().unwrap_or_else(|| value.to_owned());
        // One occurrence and all from it on (THISANDFUTURE) are two overrides
        if let Some(range) = line.params.get_param("RANGE") {
            id.push_str(&range.to_uppercase());
        }
        Some(id)
    }

    fn alarms(&self) -> Vec<Item> {
        self.items
            .iter()
            .filter(|item| item.is_alarm())
            .cloned()
            .collect()
    }

    /// Adds `alarms`, properties before the first component within this one
    fn add_alarms(&mut self, alarms: &[Item]) {
        let (properties, components): (Vec<_>, Vec<_>) = alarms
            .iter()
            .cloned()
            .partition(|item| matches!(item, Item::Property(_)));
        let end = self
            .items
            .iter()
            .position(|item| matches!(item, Item::Component(_)))
            .unwrap_or(self.items.len());
        self.items.splice(end..end, properties);
        self.items.extend(components);
    }

    /// The alarms of every main component by RECURRENCE-ID (`None`: the master)
    fn alarms_by_instance(&self) -> BTreeMap<Option<String>, Vec<Item>> {
        self.main_components()
            .map(|component| (component.recurrence_id(), component.alarms()))
            .collect()
    }

    /// Gives every main component the alarms of its RECURRENCE-ID in `alarms`, an occurrence
    /// without an entry those of the master. All alarms it had are removed.
    ///
    /// Alarms used more than once are copied up to [`MAX_COPIED_ALARMS`] bytes, further
    /// occurrences get none: many occurrences by one user must not multiply many alarms of another.
    fn replace_alarms(&mut self, alarms: &BTreeMap<Option<String>, Vec<Item>>) {
        // Size of the alarms in use, by the instance they are from
        let mut used: BTreeMap<Option<String>, usize> = BTreeMap::new();
        let mut copied = 0;
        for component in self.main_components_mut() {
            component.remove_alarms();
            let instance = component
                .recurrence_id()
                .filter(|id| alarms.contains_key(&Some(id.clone())));
            let Some(alarms) = alarms.get(&instance) else {
                continue;
            };
            if let Some(size) = used.get(&instance) {
                copied += size;
                if copied > MAX_COPIED_ALARMS {
                    continue;
                }
            } else {
                let mut text = String::new();
                for alarm in alarms {
                    alarm.emit(&mut text);
                }
                used.insert(instance, text.len());
            }
            component.add_alarms(alarms);
        }
    }

    /// Removes every alarm ([`Item::is_alarm`]) anywhere below this component
    fn remove_alarms(&mut self) {
        self.items.retain(|item| !item.is_alarm());
        for item in &mut self.items {
            if let Item::Component(component) = item {
                component.remove_alarms();
            }
        }
    }
}

/// What the level of an object depends on: the CLASS values of its main components.
///
/// Built once per object, it gives the level under any [`Policy`] without reading the object
/// again ([`Self::level`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Classes {
    /// The object cannot be read: [`HIDDEN`] under every policy
    Unreadable,
    Readable {
        /// Some main component has CLASS:CONFIDENTIAL
        confidential: bool,
        /// Some main component has a CLASS other than PUBLIC and CONFIDENTIAL
        private: bool,
        journal: bool,
    },
}

impl Classes {
    /// The classes of the iCalendar text `ics`
    #[must_use]
    pub fn of(ics: &str) -> Self {
        Component::parse(ics).map_or(Self::Unreadable, |calendar| Self::of_calendar(&calendar))
    }

    fn of_calendar(calendar: &Component) -> Self {
        let (mut confidential, mut private, mut journal) = (false, false, false);
        for component in calendar.main_components() {
            journal |= component.name == "VJOURNAL";
            for line in component.properties("CLASS") {
                // RFC 5545 section 3.8.1.3: case-insensitive, an unknown class is treated as PRIVATE
                match line.value.trim().to_uppercase().as_str() {
                    "PUBLIC" => {}
                    "CONFIDENTIAL" => confidential = true,
                    _ => private = true,
                }
            }
        }
        Self::Readable {
            confidential,
            private,
            journal,
        }
    }

    /// Whether the object can be read at all
    #[must_use]
    pub const fn readable(self) -> bool {
        matches!(self, Self::Readable { .. })
    }

    /// Whether every component is PUBLIC (also without a CLASS)
    #[must_use]
    pub const fn is_public(self) -> bool {
        matches!(
            self,
            Self::Readable {
                confidential: false,
                private: false,
                ..
            }
        )
    }

    /// Whether both have the same effective CLASS, so the same level under every policy. A missing
    /// CLASS is PUBLIC, as everywhere here. `false` if one of them is unreadable.
    #[must_use]
    pub const fn same_class(self, other: Self) -> bool {
        match (self, other) {
            (
                Self::Readable {
                    confidential,
                    private,
                    ..
                },
                Self::Readable {
                    confidential: other_confidential,
                    private: other_private,
                    ..
                },
            ) => confidential == other_confidential && private == other_private,
            _ => false,
        }
    }

    /// The level at which the object appears to sharees under `policy`.
    ///
    /// The strictest CLASS of all its components decides (one confidential occurrence of a
    /// series makes the whole series confidential).
    #[must_use]
    pub fn level(self, policy: Policy) -> u8 {
        let Self::Readable {
            confidential,
            private,
            journal,
        } = self
        else {
            return HIDDEN;
        };
        let mut level = FULL;
        if confidential {
            level = level.min(policy.confidential);
        }
        if private {
            level = level.min(policy.private);
        }
        // Journals are text: there is nothing to show of them below FULL
        if journal && level < FULL {
            HIDDEN
        } else {
            level
        }
    }
}

/// Whether the level of the iCalendar text `ics` may depend on the policy, without parsing it.
///
/// `false` only if no line is a CLASS other than PUBLIC: then the object has the same level under
/// every policy ([`FULL`], or [`HIDDEN`] if it cannot be read). It unfolds lines as the parser
/// does and answers `true` whenever it is unsure.
#[must_use]
pub fn may_depend_on_policy(ics: &str) -> bool {
    let mut lines = ics
        .split('\n')
        .map(|part| part.strip_suffix('\r').unwrap_or(part))
        .peekable();
    let mut line = String::new();
    while let Some(start) = lines.next() {
        line.clear();
        line.push_str(start);
        // A folded line continues on lines that start with a space or a tab; the parser also
        // skips empty lines within a fold (caldata's `LineReader`)
        while let Some(part) =
            lines.next_if(|part| part.is_empty() || part.starts_with([' ', '\t']))
        {
            line.push_str(part.get(1..).unwrap_or_default());
        }
        // The name as the parser reads it: up to the first `;` or `:`, upper-cased by Unicode
        // rules (`claſs` is CLASS)
        let Some(end) = line.find([';', ':']) else {
            continue;
        };
        if line[..end].to_uppercase() != "CLASS" {
            continue;
        }
        let rest = &line[end..];
        if let Some(value) = rest.strip_prefix(':') {
            if !value.trim().eq_ignore_ascii_case("PUBLIC") {
                return true;
            }
        } else {
            // Parameters: left to the parser
            return true;
        }
    }
    false
}

/// The level at which `object` appears to sharees under `policy` ([`Classes::level`]).
/// An object that cannot be read is [`HIDDEN`].
#[must_use]
pub fn level_of(object: &CalendarObject, policy: Policy) -> u8 {
    let classes = Classes::of(object.get_ics());
    if !classes.readable() {
        warn!(
            uid = object.get_uid(),
            "Calendar object cannot be read for its sharees, hidden from them"
        );
    }
    classes.level(policy)
}

fn restricted_component(component: &Component, level: u8) -> Component {
    let items = component
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Property(line) => {
                let (_, min_level) = ALLOWED.iter().find(|(name, _)| *name == line.name)?;
                if *min_level > level {
                    return None;
                }
                let params: Vec<(String, Vec<String>)> = ALLOWED_PARAMS
                    .iter()
                    .filter_map(|&param| {
                        line.params
                            .get_param(param)
                            .map(|value| (param.to_owned(), vec![value.to_owned()]))
                    })
                    .collect();
                Some(Item::Property(ContentLine {
                    name: line.name.clone(),
                    params: ContentLineParams::from(params),
                    value: line.value.clone(),
                }))
            }
            // Alarms, locations, participants, ...: none below FULL
            Item::Component(_) => None,
        })
        .collect();
    Component {
        name: component.name.clone(),
        items,
    }
}

fn restricted_calendar(calendar: &Component, level: u8) -> Component {
    let mut items = vec![];
    let mut components = vec![];
    let mut tzids = HashSet::new();
    for item in &calendar.items {
        match item {
            Item::Property(line) if ALLOWED_CALENDAR.contains(&line.name.as_str()) => {
                items.push(Item::Property(ContentLine {
                    name: line.name.clone(),
                    params: ContentLineParams::default(),
                    value: line.value.clone(),
                }));
            }
            Item::Component(component) if MAIN_COMPONENTS.contains(&component.name.as_str()) => {
                let restricted = restricted_component(component, level);
                for item in &restricted.items {
                    if let Item::Property(line) = item
                        && let Some(tzid) = line.params.get_tzid()
                    {
                        tzids.insert(tzid.to_owned());
                    }
                }
                components.push(Item::Component(restricted));
            }
            _ => {}
        }
    }
    // The time zones the kept properties refer to
    for item in &calendar.items {
        if let Item::Component(component) = item
            && component.name == "VTIMEZONE"
            && component
                .properties("TZID")
                .any(|line| tzids.contains(&line.value))
        {
            items.push(item.clone());
        }
    }
    items.extend(components);
    Component {
        name: calendar.name.clone(),
        items,
    }
}

/// `object` as a sharee sees it at `level`; `None` if the sharee does not see it at all
/// (also if no view can be built: never an error, never the raw data).
#[must_use]
pub fn view(object: &CalendarObject, level: u8) -> Option<CalendarObject> {
    if level == HIDDEN {
        return None;
    }
    let Some(mut calendar) = Component::parse(object.get_ics()) else {
        warn!(
            uid = object.get_uid(),
            "Calendar object cannot be read for its sharees, hidden from them"
        );
        return None;
    };
    let view = if level >= FULL {
        calendar.remove_alarms();
        calendar
    } else {
        if calendar
            .main_components()
            .any(|component| component.name == "VJOURNAL")
        {
            return None;
        }
        restricted_calendar(&calendar, level)
    };
    let view = CalendarObject::from_ics(view.to_ics());
    if view.is_err() {
        warn!(
            uid = object.get_uid(),
            level, "No view of a calendar object can be built for its sharees, hidden from them"
        );
    }
    view.ok()
}

/// [`view`] at the level `policy` gives the object
#[must_use]
pub fn view_for(object: &CalendarObject, policy: Policy) -> Option<CalendarObject> {
    view(object, level_of(object, policy))
}

/// What a sharee with write access sends, with the alarms of what is stored.
///
/// Every component keeps the alarms of the stored component with the same RECURRENCE-ID, a new
/// occurrence those of the stored master; alarms the sharee sent are dropped. With nothing
/// stored the result has no alarms. `None` if either cannot be read.
#[must_use]
pub fn with_stored_alarms(
    sent: &CalendarObject,
    stored: Option<&CalendarObject>,
) -> Option<CalendarObject> {
    let mut sent = Component::parse(sent.get_ics())?;
    let stored_alarms = match stored {
        Some(stored) => Component::parse(stored.get_ics())?.alarms_by_instance(),
        None => BTreeMap::new(),
    };
    sent.replace_alarms(&stored_alarms);
    CalendarObject::from_ics(sent.to_ics()).ok()
}

/// The alarms of `object` alone, as [`personal_view`] takes them: a VCALENDAR with only the
/// RECURRENCE-ID and the VALARMs of every main component. `None` if there are no alarms.
#[must_use]
pub fn alarms_of(object: &CalendarObject) -> Option<String> {
    let calendar = Component::parse(object.get_ics())?;
    if calendar
        .main_components()
        .all(|component| component.alarms().is_empty())
    {
        return None;
    }
    // Also components without alarms: an occurrence may have none where the master has some
    let items = calendar
        .main_components()
        .map(|component| {
            let mut items: Vec<_> = component
                .properties("RECURRENCE-ID")
                .cloned()
                .map(Item::Property)
                .collect();
            items.extend(component.alarms());
            Item::Component(Component {
                name: component.name.clone(),
                items,
            })
        })
        .collect();
    Some(
        Component {
            name: calendar.name,
            items,
        }
        .to_ics(),
    )
}

/// Who created an object of a shared calendar, as seen by one of its users
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Creator {
    /// The one who looks at it
    Viewer,
    /// The owner of the calendar, who set the [`Policy`] for its private objects
    Owner,
    /// Another sharee
    Other,
}

/// The level of `object` for one sharee. Who created an object sees it in full. The policy is for
/// the owner's objects: what another sharee created and did not make PUBLIC is always hidden.
#[must_use]
pub fn personal_level(object: &CalendarObject, policy: Policy, creator: Creator) -> u8 {
    match creator {
        Creator::Viewer => FULL,
        Creator::Owner => level_of(object, policy),
        Creator::Other => owner_level(object, creator),
    }
}

/// The level of `object` for the owner of the calendar: [`FULL`], but [`HIDDEN`] if a sharee
/// created it and did not make it PUBLIC
#[must_use]
pub fn owner_level(object: &CalendarObject, creator: Creator) -> u8 {
    if creator == Creator::Other && !Classes::of(object.get_ics()).is_public() {
        HIDDEN
    } else {
        FULL
    }
}

/// `object` as one sharee sees it: at its [`personal_level`] and, in full, with the sharee's
/// own `alarms` ([`alarms_of`])
#[must_use]
pub fn personal_view(
    object: &CalendarObject,
    policy: Policy,
    creator: Creator,
    alarms: Option<&str>,
) -> Option<CalendarObject> {
    let level = personal_level(object, policy, creator);
    let seen = view(object, level)?;
    let Some(alarms) = alarms.filter(|_| level >= FULL) else {
        return Some(seen);
    };
    let with_alarms = || {
        let mut calendar = Component::parse(seen.get_ics())?;
        calendar.replace_alarms(&Component::parse(alarms)?.alarms_by_instance());
        CalendarObject::from_ics(calendar.to_ics()).ok()
    };
    with_alarms().or_else(|| {
        warn!(
            uid = object.get_uid(),
            "The alarms of a sharee cannot be read"
        );
        Some(seen.clone())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    fn ics(lines: &str) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VEVENT\r\nUID:u\r\n\
             DTSTAMP:20260101T000000Z\r\nDTSTART:20260105T100000Z\r\n{lines}END:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    }

    #[rstest]
    #[case("", false)]
    #[case("CLASS:PUBLIC\r\n", false)]
    #[case("class:public \r\n", false)]
    #[case("SUMMARY:CLASS:PRIVATE\r\n", false)]
    #[case("X-CLASS:PRIVATE\r\nCLASSES:PRIVATE\r\n", false)]
    #[case("CLASS:PRIVATE\r\n", true)]
    #[case("Class:Confidential\r\n", true)]
    #[case("CLASS:X-SECRET\r\n", true)]
    #[case("CLASS;X-P=1:PUBLIC\r\n", true)]
    // Folded anywhere, also within the name
    #[case("CLA\r\n SS:PRIVATE\r\n", true)]
    #[case("CLASS:PUB\r\n\tLIC\r\n", false)]
    #[case("CLASS:PUBLIC\r\n X\r\n", true)]
    // An empty line within a fold, as the parser skips it
    #[case("CLA\r\n\r\n SS:PRIVATE\r\n", true)]
    #[case("CLASS:PUBLIC\r\n\r\n X\r\n", true)]
    // Names upper-cased by Unicode rules, as the parser does
    #[case("cla\u{17f}s:PRIVATE\r\n", true)]
    #[case("CLASS :PRIVATE\r\n", false)]
    fn test_prefilter(#[case] lines: &str, #[case] depends: bool) {
        assert_eq!(may_depend_on_policy(&ics(lines)), depends, "{lines:?}");
    }

    /// Whatever the prefilter lets through unparsed has one level under every policy
    #[rstest]
    #[case("")]
    #[case("CLASS:PUBLIC\r\n")]
    #[case("SUMMARY:CLASS:PRIVATE\r\n")]
    #[case("CLASS :PRIVATE\r\n")]
    fn test_prefilter_skips_only_policy_independent(#[case] lines: &str) {
        let ics = ics(lines);
        assert!(!may_depend_on_policy(&ics));
        let classes = Classes::of(&ics);
        for private in HIDDEN..=FULL {
            for confidential in HIDDEN..=private {
                let policy = Policy::new(private, confidential).unwrap();
                assert_eq!(classes.level(policy), FULL);
            }
        }
        // Text that cannot be read: hidden under every policy
        let broken = Classes::of(&ics.replace("END:VEVENT", "END:VTODO"));
        assert!(!broken.readable());
        assert_eq!(broken.level(Policy::new(FULL, FULL).unwrap()), HIDDEN);
    }

    #[test]
    fn test_classes_levels() {
        let policy = Policy::new(3, 1).unwrap();
        assert_eq!(Classes::of(&ics("CLASS:PRIVATE\r\n")).level(policy), 3);
        assert_eq!(Classes::of(&ics("CLASS:CONFIDENTIAL\r\n")).level(policy), 1);
        assert_eq!(Classes::of(&ics("CLASS:X-OTHER\r\n")).level(policy), 3);
        assert_eq!(Classes::of(&ics("CLASS:PUBLIC\r\n")).level(policy), FULL);
    }

    #[test]
    fn test_personal_alarms() {
        fn alarm(name: &str) -> String {
            format!(
                "BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:{name}\r\nTRIGGER:-PT5M\r\nEND:VALARM\r\n"
            )
        }
        fn series(master: &str, occurrences: &[(&str, &str)]) -> CalendarObject {
            use std::fmt::Write;
            let mut events = format!(
                "BEGIN:VEVENT\r\nUID:u\r\nDTSTAMP:20260101T000000Z\r\nDTSTART:20260105T100000Z\r\n\
                 RRULE:FREQ=DAILY\r\n{master}END:VEVENT\r\n"
            );
            for (id, extra) in occurrences {
                write!(
                    events,
                    "BEGIN:VEVENT\r\nUID:u\r\nDTSTAMP:20260101T000000Z\r\nRECURRENCE-ID:{id}\r\n\
                     DTSTART:{id}\r\n{extra}END:VEVENT\r\n"
                )
                .unwrap();
            }
            CalendarObject::from_ics(format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\n{events}END:VCALENDAR\r\n"
            ))
            .unwrap()
        }
        let (first, second) = ("20260106T100000Z", "20260107T100000Z");
        let policy = Policy::default();

        assert_eq!(alarms_of(&series("", &[(first, "")])), None);
        // The sharee wants no alarm for the first occurrence
        let mine = series(&alarm("Mine"), &[(first, "")]);
        let alarms = alarms_of(&mine).unwrap();
        // Nothing but the alarms is stored
        assert!(
            !alarms.contains("DTSTART") && !alarms.contains("UID"),
            "{alarms}"
        );
        // What it sent is what it sees
        let stored = with_stored_alarms(&mine, None).unwrap();
        assert!(!stored.get_ics().contains("VALARM"));
        let seen = personal_view(&stored, policy, Creator::Owner, Some(&alarms)).unwrap();
        assert_eq!(seen.get_ics(), mine.get_ics());

        // An occurrence the owner adds has the alarm of the series, those of the owner are gone
        let stored = series(&alarm("Owner"), &[(first, &alarm("Owner")), (second, "")]);
        let seen = personal_view(&stored, policy, Creator::Owner, Some(&alarms)).unwrap();
        assert_eq!(
            seen.get_ics(),
            series(&alarm("Mine"), &[(first, ""), (second, &alarm("Mine"))]).get_ics()
        );

        // The series rewritten in another time zone: still the same occurrences
        let zone = "BEGIN:VTIMEZONE\r\nTZID:Europe/Berlin\r\nBEGIN:STANDARD\r\n\
             DTSTART:19701025T030000\r\nTZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\n\
             END:STANDARD\r\nEND:VTIMEZONE\r\n";
        let zoned = stored
            .get_ics()
            .replacen("BEGIN:VEVENT", &format!("{zone}BEGIN:VEVENT"), 1)
            .replace("DTSTART:2026", "DTSTART;TZID=Europe/Berlin:2026")
            .replace("RECURRENCE-ID:", "RECURRENCE-ID;TZID=Europe/Berlin:")
            .replace("T100000Z", "T110000");
        let zoned = CalendarObject::from_ics(zoned).unwrap();
        let seen = personal_view(&zoned, policy, Creator::Owner, Some(&alarms)).unwrap();
        assert_eq!(seen.get_ics().matches("Mine").count(), 2);

        // Overrides of one occurrence and of all from it on
        let mine = CalendarObject::from_ics(
            series("", &[(first, &alarm("This")), (first, &alarm("Future"))])
                .get_ics()
                .to_owned(),
        );
        assert!(mine.is_ok());
        let mine = mine.unwrap().get_ics().to_owned();
        let at = mine.rfind("RECURRENCE-ID:").unwrap();
        let mine = format!(
            "{}RECURRENCE-ID;RANGE=THISANDFUTURE:{}",
            &mine[..at],
            &mine[at + "RECURRENCE-ID:".len()..]
        );
        let mine = CalendarObject::from_ics(mine).unwrap();
        let stored = with_stored_alarms(&mine, None).unwrap();
        let seen =
            personal_view(&stored, policy, Creator::Owner, alarms_of(&mine).as_deref()).unwrap();
        assert_eq!(seen.get_ics(), mine.get_ics());

        // Dismissing and snoozing in Thunderbird
        let dismissed = "X-MOZ-LASTACK:20260106T095500Z\r\nX-MOZ-SNOOZE-TIME-1767693600000000:20260106T100500Z\r\n";
        let mine = series(&format!("{dismissed}{}", alarm("Mine")), &[]);
        let stored = with_stored_alarms(&mine, Some(&series(&alarm("Owner"), &[]))).unwrap();
        assert!(!stored.get_ics().contains("X-MOZ"));
        let seen =
            personal_view(&stored, policy, Creator::Owner, alarms_of(&mine).as_deref()).unwrap();
        assert_eq!(seen.get_ics(), mine.get_ics());
        let seen = personal_view(&mine, policy, Creator::Owner, None).unwrap();
        assert!(!seen.get_ics().contains("X-MOZ") && !seen.get_ics().contains("VALARM"));

        // Many alarms on many occurrences do not multiply without limit
        let days: Vec<_> = (0..400)
            .map(|day| format!("2027{:02}{:02}T100000Z", day / 28 % 12 + 1, day % 28 + 1))
            .collect();
        let many: Vec<_> = days.iter().map(|day| (day.as_str(), "")).collect();
        let alarms = alarms_of(&series(&alarm("Mine").repeat(400), &[])).unwrap();
        let seen =
            personal_view(&series("", &many), policy, Creator::Owner, Some(&alarms)).unwrap();
        assert!(seen.get_ics().len() < 2 * MAX_COPIED_ALARMS);
        assert!(seen.get_ics().matches("Mine").count() > 400);
        // Nor on many overrides of the same occurrence
        let alarms = alarms_of(&series("", &[(first, &alarm("Mine").repeat(400))])).unwrap();
        let same = series("", &vec![(first, ""); 400]);
        let seen = personal_view(&same, policy, Creator::Owner, Some(&alarms)).unwrap();
        assert!(seen.get_ics().len() < 2 * MAX_COPIED_ALARMS);
        assert!(seen.get_ics().matches("Mine").count() > 400);
        let alarms = alarms_of(&series(&alarm("Mine").repeat(3), &[])).unwrap();
        let seen =
            personal_view(&series("", &many), policy, Creator::Owner, Some(&alarms)).unwrap();
        assert_eq!(seen.get_ics().matches("Mine").count(), 3 * 401);

        // Never on less than the full object, and unreadable alarms hide nothing
        let private = CalendarObject::from_ics(ics("CLASS:PRIVATE\r\nSUMMARY:x\r\n")).unwrap();
        let busy = Policy::new(BUSY, HIDDEN).unwrap();
        let view = |creator, alarms| personal_view(&private, busy, creator, alarms).unwrap();
        let own = alarm("Mine");
        let alarms =
            format!("BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\n{own}END:VEVENT\r\nEND:VCALENDAR\r\n");
        assert!(
            !view(Creator::Owner, Some(&alarms))
                .get_ics()
                .contains("VALARM")
        );
        assert!(
            view(Creator::Viewer, Some(&alarms))
                .get_ics()
                .contains("Mine")
        );
        assert!(
            view(Creator::Viewer, Some("broken"))
                .get_ics()
                .contains("SUMMARY:x")
        );
        assert!(personal_view(&private, policy, Creator::Owner, None).is_none());

        // Private objects of a sharee: nobody else sees them, whatever the owner sets
        let everything = Policy::new(FULL, FULL).unwrap();
        for class in ["PRIVATE", "CONFIDENTIAL", "X-OTHER"] {
            let private = CalendarObject::from_ics(ics(&format!("CLASS:{class}\r\n"))).unwrap();
            assert_eq!(personal_level(&private, everything, Creator::Other), HIDDEN);
            assert_eq!(owner_level(&private, Creator::Other), HIDDEN);
            assert_eq!(owner_level(&private, Creator::Owner), FULL);
        }
        let public = CalendarObject::from_ics(ics("CLASS:PUBLIC\r\n")).unwrap();
        assert_eq!(personal_level(&public, policy, Creator::Other), FULL);
        assert_eq!(owner_level(&public, Creator::Other), FULL);
    }
}
