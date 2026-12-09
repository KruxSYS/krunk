//! Password rules (Krunk 0.35.0): Apple's `passwordrules` grammar, the per-site rules of
//! Apple's password-manager-resources (`assets/password-rules/`, MIT, pinned in
//! `password-rules.lock`), and how a site's rule, a field's `passwordrules` attribute and the
//! field's length limits combine into one rule for the generator.
//!
//! The grammar: properties separated by `;`, each `name: value`. `minlength`, `maxlength` and
//! `max-consecutive` take a number; `required` and `allowed` take a comma-separated list of the
//! classes `upper`, `lower`, `digit`, `special`, `ascii-printable` and `unicode`, or of custom
//! sets in brackets (`[-!@#]`: a `-` only as the first character, a `]` only as the last).
//! Each `required` is a set the password needs at least one character of; all `allowed` sets
//! together (and the required ones) are the characters it may use. Unknown properties and
//! values are ignored. Krunk only makes ASCII passwords, so `unicode` counts as
//! `ascii-printable`.

use std::collections::HashMap;
use std::sync::OnceLock;

/// A set of ASCII characters: bit `n` is the character with code `n`.
pub type Set = u128;

const fn set_of(chars: &[u8]) -> Set {
    let mut s = 0u128;
    let mut i = 0;
    while i < chars.len() {
        s |= 1u128 << chars[i];
        i += 1;
    }
    s
}

const fn range(first: u8, last: u8) -> Set {
    let mut s = 0u128;
    let mut c = first;
    while c <= last {
        s |= 1u128 << c;
        c += 1;
    }
    s
}

pub const UPPER: Set = range(b'A', b'Z');
pub const LOWER: Set = range(b'a', b'z');
pub const DIGIT: Set = range(b'0', b'9');
/// Apple's `special`: the space and ``-~!@#$%^&*_+=`|(){}[:;"'<>,.?]``.
pub const SPECIAL: Set = set_of(b"-~!@#$%^&*_+=`|(){}[:;\"'<>,.?] ");
/// The space to `~`.
pub const ASCII_PRINTABLE: Set = range(b' ', b'~');
/// Every printable character that is neither a letter, a digit nor the space.
const PUNCT: Set = ASCII_PRINTABLE & !UPPER & !LOWER & !DIGIT & !(1u128 << b' ');

/// The characters of `s` in code order.
pub fn chars_of(s: Set) -> Vec<u8> {
    (0u8..128).filter(|&c| s & (1u128 << c) != 0).collect()
}

/// Is `c` in `s`?
pub fn contains(s: Set, c: char) -> bool {
    (c as u32) < 128 && s & (1u128 << c as u32) != 0
}

/// A parsed rule. `None` and empty mean "no constraint".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rules {
    pub min_length: Option<u32>,
    pub max_length: Option<u32>,
    /// No run of one character longer than this.
    pub max_consecutive: Option<u32>,
    /// Sets the password needs at least one character of each (none is a subset of another).
    pub required: Vec<Set>,
    /// The `allowed` sets together, when the rule has any.
    pub allowed: Option<Set>,
}

impl Rules {
    /// Parses a rule; never fails (what cannot be read is left out).
    pub fn parse(text: &str) -> Rules {
        let mut r = Rules::default();
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            // Name, up to ':' (or a stray ';').
            let start = i;
            while i < chars.len() && chars[i] != ':' && chars[i] != ';' {
                i += 1;
            }
            let name: String = chars[start..i].iter().collect::<String>().trim().to_ascii_lowercase();
            if i >= chars.len() || chars[i] == ';' {
                i += 1;
                continue;
            }
            i += 1; // ':'
                    // The value, up to a ';' outside a custom set.
            let mut items: Vec<Item> = Vec::new();
            let mut word = String::new();
            while i < chars.len() && chars[i] != ';' {
                let c = chars[i];
                if c == '[' {
                    let (set, next) = custom_set(&chars, i + 1);
                    items.push(Item::Set(set));
                    i = next;
                    continue;
                }
                if c == ',' {
                    push_word(&mut items, &mut word);
                } else if !c.is_whitespace() {
                    word.push(c);
                }
                i += 1;
            }
            push_word(&mut items, &mut word);
            i += 1; // ';'
            r.apply(&name, &items);
        }
        r.normalize();
        r
    }

    fn apply(&mut self, name: &str, items: &[Item]) {
        let number = || match items {
            [Item::Word(w)] => w.parse::<u32>().ok(),
            _ => None,
        };
        let set = || {
            items.iter().fold(0u128, |acc, it| {
                acc | match it {
                    Item::Set(s) => *s,
                    Item::Word(w) => class(w).unwrap_or(0),
                }
            })
        };
        match name {
            "minlength" => {
                if let Some(n) = number() {
                    self.min_length = Some(self.min_length.map_or(n, |m| m.max(n)));
                }
            }
            "maxlength" => {
                if let Some(n) = number().filter(|&n| n > 0) {
                    self.max_length = Some(self.max_length.map_or(n, |m| m.min(n)));
                }
            }
            "max-consecutive" => {
                if let Some(n) = number().filter(|&n| n > 0) {
                    self.max_consecutive = Some(self.max_consecutive.map_or(n, |m| m.min(n)));
                }
            }
            "required" => {
                let s = set();
                if s != 0 {
                    self.required.push(s);
                }
            }
            "allowed" => {
                let s = set();
                if s != 0 {
                    self.allowed = Some(self.allowed.unwrap_or(0) | s);
                }
            }
            _ => {}
        }
    }

    /// Drops repeated required sets and those that include another one (any character of
    /// the smaller set satisfies both).
    fn normalize(&mut self) {
        let sets = std::mem::take(&mut self.required);
        for (i, &s) in sets.iter().enumerate() {
            let covered = sets.iter().enumerate().any(|(j, &o)| {
                // `o` is a strict subset, or the same set seen earlier.
                (o & !s == 0) && (o != s || j < i)
            });
            if !covered {
                self.required.push(s);
            }
        }
    }

    /// The characters the password may use, or `None` when the rule does not say.
    pub fn permitted(&self) -> Option<Set> {
        if self.allowed.is_none() && self.required.is_empty() {
            return None;
        }
        Some(self.required.iter().fold(self.allowed.unwrap_or(0), |a, s| a | s))
    }

    /// The rule that both `self` and `other` are satisfied by: the larger minimum, the smaller
    /// maximum and run limit, the characters both permit, and every required set (cut to them).
    pub fn and(&self, other: &Rules) -> Rules {
        fn both(a: Option<u32>, b: Option<u32>, f: fn(u32, u32) -> u32) -> Option<u32> {
            match (a, b) {
                (Some(x), Some(y)) => Some(f(x, y)),
                (x, y) => x.or(y),
            }
        }
        let permitted = match (self.permitted(), other.permitted()) {
            (Some(a), Some(b)) => Some(a & b),
            (a, b) => a.or(b),
        };
        let mut r = Rules {
            min_length: both(self.min_length, other.min_length, u32::max),
            max_length: both(self.max_length, other.max_length, u32::min),
            max_consecutive: both(self.max_consecutive, other.max_consecutive, u32::min),
            required: self.required.iter().chain(&other.required).map(|&s| s & permitted.unwrap_or(!0)).collect(),
            allowed: permitted,
        };
        r.normalize();
        r
    }

    /// The length range of a password for this rule: at least 1 and the number of required
    /// sets, at most `maxlength` (or 128, or `minlength` if that is more).
    pub fn length_range(&self) -> (u32, u32) {
        let lo = self.min_length.unwrap_or(1).max(1).max(self.required.len() as u32);
        let hi = self.max_length.unwrap_or(u32::MAX).min(super::MAX_LEN.max(lo));
        (lo, hi)
    }

    /// Why no password can satisfy this rule, if none can.
    pub fn problem(&self) -> Option<&'static str> {
        let (lo, hi) = self.length_range();
        if lo > hi {
            return Some("the minimum length is above the maximum");
        }
        if lo > LONGEST {
            return Some("the minimum length is too long");
        }
        if self.permitted() == Some(0) || self.required.contains(&0) {
            return Some("no character is allowed for a required set");
        }
        if let (Some(n), Some(p)) = (self.max_consecutive, self.permitted()) {
            if p.count_ones() == 1 && lo > n {
                return Some("one allowed character and a limit on runs");
            }
        }
        None
    }
}

/// Passwords are never longer than this, whatever a rule's minimum (the sampler's limit).
pub const LONGEST: u32 = 256;

enum Item {
    Word(String),
    Set(Set),
}

fn push_word(items: &mut Vec<Item>, word: &mut String) {
    if !word.is_empty() {
        items.push(Item::Word(std::mem::take(word)));
    }
}

/// A named class.
fn class(name: &str) -> Option<Set> {
    Some(match name.to_ascii_lowercase().as_str() {
        "upper" => UPPER,
        "lower" => LOWER,
        "digit" => DIGIT,
        "special" => SPECIAL,
        // Krunk makes ASCII passwords only.
        "ascii-printable" | "unicode" => ASCII_PRINTABLE,
        _ => return None,
    })
}

/// A custom set starting after its `[` at `i`: the set and where parsing goes on. As in Apple's
/// parser, a `-` counts only as the first character, `]]` is a `]` that ends the set, and
/// characters outside printable ASCII are left out.
fn custom_set(chars: &[char], mut i: usize) -> (Set, usize) {
    let first = i;
    let mut s = 0u128;
    while i < chars.len() && chars[i] != ']' {
        let c = chars[i];
        if (c != '-' || i == first) && (' '..='~').contains(&c) {
            s |= 1u128 << c as u32;
        }
        i += 1;
    }
    if i + 1 < chars.len() && chars[i + 1] == ']' {
        s |= 1u128 << b']';
        i += 1;
    }
    (s, i + 1)
}

/// The rule's text in the grammar (`parse` of it gives the same rule).
impl std::fmt::Display for Rules {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut parts = Vec::new();
        if let Some(n) = self.min_length {
            parts.push(format!("minlength: {n}"));
        }
        if let Some(n) = self.max_length {
            parts.push(format!("maxlength: {n}"));
        }
        if let Some(n) = self.max_consecutive {
            parts.push(format!("max-consecutive: {n}"));
        }
        for &s in &self.required {
            parts.push(format!("required: {}", set_text(s)));
        }
        if let Some(s) = self.allowed {
            parts.push(format!("allowed: {}", set_text(s)));
        }
        write!(f, "{}", parts.join("; "))?;
        if !parts.is_empty() {
            f.write_str(";")?;
        }
        Ok(())
    }
}

/// A set as class names and one custom set (`-` first, `]` last).
fn set_text(s: Set) -> String {
    if s & ASCII_PRINTABLE == ASCII_PRINTABLE {
        return "ascii-printable".into();
    }
    let mut rest = s;
    let mut items = Vec::new();
    for (name, c) in [("upper", UPPER), ("lower", LOWER), ("digit", DIGIT), ("special", SPECIAL)] {
        if rest & c == c {
            items.push(name.to_string());
            rest &= !c;
        }
    }
    if rest != 0 {
        let mut custom = String::from("[");
        if contains(rest, '-') {
            custom.push('-');
        }
        for c in chars_of(rest & !set_of(b"-]")) {
            custom.push(c as char);
        }
        if contains(rest, ']') {
            custom.push(']');
        }
        custom.push(']');
        items.push(custom);
    }
    items.join(", ")
}

/// Does `password` satisfy `rules`?
pub fn satisfies(rules: &Rules, password: &str) -> bool {
    let len = password.chars().count() as u32;
    if rules.min_length.is_some_and(|n| len < n) || rules.max_length.is_some_and(|n| len > n) {
        return false;
    }
    if let Some(p) = rules.permitted() {
        if !password.chars().all(|c| contains(p, c)) {
            return false;
        }
    }
    if !rules.required.iter().all(|&s| password.chars().any(|c| contains(s, c))) {
        return false;
    }
    if let Some(n) = rules.max_consecutive {
        let mut run = 0;
        let mut last = None;
        for c in password.chars() {
            run = if Some(c) == last { run + 1 } else { 1 };
            last = Some(c);
            if run > n {
                return false;
            }
        }
    }
    true
}

// ------------------------------------------------------------ the per-site rules

const SITE_RULES_JSON: &str = include_str!("../../../assets/password-rules/password-rules.json");

/// Host → rule text, from the vendored file.
fn site_rules() -> &'static HashMap<String, String> {
    static TABLE: OnceLock<HashMap<String, String>> = OnceLock::new();
    TABLE.get_or_init(|| {
        #[derive(serde::Deserialize)]
        struct Quirk {
            #[serde(rename = "password-rules")]
            rules: String,
        }
        let raw: HashMap<String, Quirk> = serde_json::from_str(SITE_RULES_JSON).unwrap_or_default();
        raw.into_iter().map(|(host, q)| (host.to_ascii_lowercase(), q.rules)).collect()
    })
}

/// The site rule for `host`: its own, else its registrable domain's.
pub fn site_rule(host: &str) -> Option<Rules> {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let table = site_rules();
    let text = table.get(&host).or_else(|| psl::domain_str(&host).and_then(|d| table.get(d)))?;
    Some(Rules::parse(text))
}

/// What a password field says about itself: its `passwordrules` attribute (at most 512
/// characters are read) and its `minlength`/`maxlength` (0: none).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FieldAttrs {
    pub rules: String,
    pub min_length: u32,
    pub max_length: u32,
}

/// The rule chosen for a field, and why a stricter combination was dropped, if one was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chosen {
    pub rules: Rules,
    pub fallback: Option<String>,
}

/// The rule for a new password on `host` in a field with `attrs`: the site's rule, the
/// field's attribute and its length limits together (the stricter limit wins). When they
/// contradict each other: the site's rule with the field's limits, then the site's rule
/// alone, then the field's limits alone, then no rule (Krunk's own generator). The field's
/// limits are kept as long as possible because the field itself enforces them.
pub fn rules_for(host: &str, attrs: &FieldAttrs) -> Chosen {
    let attr = Some(attrs.rules.as_str())
        .filter(|t| !t.trim().is_empty() && t.len() <= 512)
        .map(Rules::parse)
        .filter(|r| *r != Rules::default());
    let field = Rules {
        min_length: Some(attrs.min_length).filter(|&n| n > 0),
        max_length: Some(attrs.max_length).filter(|&n| n > 0),
        ..Rules::default()
    };
    merge(site_rule(host).as_ref(), attr.as_ref(), &field)
}

/// See [`rules_for`].
pub fn merge(site: Option<&Rules>, attr: Option<&Rules>, field: &Rules) -> Chosen {
    let none = Rules::default();
    let site = site.unwrap_or(&none);
    let attr = attr.unwrap_or(&none);
    let candidates = [
        ("the site's rule, the field's rule and its limits", site.and(attr).and(field)),
        ("the site's rule and the field's limits", site.and(field)),
        ("the site's rule", site.clone()),
        ("the field's limits", field.clone()),
    ];
    let mut first_problem = None;
    for (what, r) in candidates {
        match r.problem() {
            None => {
                let fallback = first_problem.map(|(w, p)| format!("{w}: {p}; using {what}"));
                return Chosen { rules: r, fallback };
            }
            Some(p) => {
                first_problem.get_or_insert((what, p));
            }
        }
    }
    let fallback = first_problem.map(|(w, p)| format!("{w}: {p}; using Krunk's own generator"));
    Chosen { rules: Rules::default(), fallback }
}

// ------------------------------------------------------------ generating

/// Krunk's own alphabets (no look-alikes), see `super::generate`.
const K_LOWER: Set = set_of(super::LOWER);
const K_UPPER: Set = set_of(super::UPPER);
const K_DIGITS: Set = set_of(super::DIGITS);
const K_SYMBOLS: Set = set_of(super::SYMBOLS);

/// The characters to draw from for `s`: Krunk's letters and digits (and symbols when wanted:
/// Krunk's own where the set has some, else any punctuation of the set) where the set has
/// them, else the set without the space, else the set.
fn preferred(s: Set, symbols: bool) -> Set {
    let alnum = s & (K_LOWER | K_UPPER | K_DIGITS);
    let sym = if !symbols {
        0
    } else if s & K_SYMBOLS != 0 {
        s & K_SYMBOLS
    } else {
        s & PUNCT
    };
    if alnum | sym != 0 {
        return alnum | sym;
    }
    let no_space = s & !(1u128 << b' ');
    if no_space != 0 {
        no_space
    } else {
        s
    }
}

fn pick(s: Set) -> Result<u8, getrandom::Error> {
    let chars = chars_of(s);
    Ok(chars[super::below(chars.len())?])
}

/// A password for `rules` with the user's settings: the user's length within the rule's
/// range; one character of each required set (and, room permitting, of each of Krunk's
/// classes the rule allows); only permitted characters (Krunk's alphabets when the rule does
/// not say, symbols only when the user wants them unless the rule requires them); no run of
/// one character longer than `max-consecutive`. Uniform sampling with the OS's randomness.
/// The empty rule gives exactly [`super::generate`]'s password.
pub fn generate_for(rules: &Rules, prefs: &super::Passgen) -> Result<zeroize::Zeroizing<String>, getrandom::Error> {
    if *rules == Rules::default() || rules.problem().is_some() {
        return super::generate(prefs.length, prefs.symbols);
    }
    let (lo, hi) = rules.length_range();
    let len = prefs.length.clamp(lo, hi) as usize;
    let pool = match rules.permitted() {
        Some(p) => preferred(p, prefs.symbols),
        None => K_LOWER | K_UPPER | K_DIGITS | if prefs.symbols { K_SYMBOLS } else { 0 },
    };
    // What each guaranteed character is drawn from.
    let mut needs: Vec<Set> =
        rules.required.iter().map(|&s| if s & pool != 0 { s & pool } else { preferred(s, true) }).collect();
    for class in [K_LOWER, K_UPPER, K_DIGITS, K_SYMBOLS] {
        let c = class & pool;
        if needs.len() < len && c != 0 && !rules.required.iter().any(|&r| r & !class == 0) {
            needs.push(c);
        }
    }
    for _ in 0..100 {
        if let Some(pw) = attempt(len, &needs, pool, rules.max_consecutive)? {
            if satisfies(rules, &pw) {
                return Ok(pw);
            }
        }
    }
    super::generate(prefs.length, prefs.symbols)
}

/// One try: the guaranteed characters at random places, then the rest left to right, never
/// making a run longer than `max_run`. `None` when a place had no character left to take.
fn attempt(
    len: usize,
    needs: &[Set],
    pool: Set,
    max_run: Option<u32>,
) -> Result<Option<zeroize::Zeroizing<String>>, getrandom::Error> {
    let mut places: Vec<usize> = (0..len).collect();
    for i in (1..len).rev() {
        let j = super::below(i + 1)?;
        places.swap(i, j);
    }
    let mut out = zeroize::Zeroizing::new(vec![0u8; len]);
    let mut fixed = vec![false; len];
    for (&need, &at) in needs.iter().zip(&places) {
        out[at] = pick(need)?;
        fixed[at] = true;
    }
    for i in 0..len {
        if fixed[i] {
            continue;
        }
        let mut choices = pool;
        if let Some(n) = max_run {
            let mut near = Vec::with_capacity(2);
            if i > 0 {
                near.push(out[i - 1]);
            }
            if i + 1 < len && fixed[i + 1] {
                near.push(out[i + 1]);
            }
            for c in near {
                let left = out[..i].iter().rev().take_while(|&&b| b == c).count();
                let right = (i + 1..len).take_while(|&j| fixed[j] && out[j] == c).count();
                if left + 1 + right > n as usize {
                    choices &= !(1u128 << c);
                }
            }
        }
        if choices == 0 {
            return Ok(None);
        }
        out[i] = pick(choices)?;
    }
    // All bytes are ASCII.
    Ok(Some(zeroize::Zeroizing::new(out.iter().map(|&b| b as char).collect())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::passgen::Passgen;

    fn prefs(length: u32, symbols: bool) -> Passgen {
        Passgen { length, symbols }
    }

    #[test]
    fn parses_the_grammar() {
        let r = Rules::parse(
            "minlength: 8; maxlength: 12; required: upper; required: lower; required: digit; required: [-~!@#$%^&*()_=+,<.> ];",
        );
        assert_eq!((r.min_length, r.max_length, r.max_consecutive), (Some(8), Some(12), None));
        assert_eq!(r.required.len(), 4);
        assert_eq!(r.required[..3], [UPPER, LOWER, DIGIT]);
        assert_eq!(r.required[3], set_of(b"-~!@#$%^&*()_=+,<.> "));
        assert_eq!(r.permitted(), Some(UPPER | LOWER | DIGIT | set_of(b"-~!@#$%^&*()_=+,<.> ")));
        // `]]` is a `]` that closes the set, a `;` inside a set is a character, a `-` after the
        // first place is dropped, and so are non-ASCII characters.
        let r = Rules::parse("allowed: lower, [;x-]]; max-consecutive: 2");
        assert_eq!(r.allowed, Some(LOWER | set_of(b";x]")));
        assert_eq!(r.max_consecutive, Some(2));
        assert_eq!(Rules::parse("required: [-’a]").required, vec![set_of(b"-a")]);
        // Unknown properties and classes, junk and case are tolerated.
        let r = Rules::parse("MinLength: 10; foo: bar; required: nonsense; ; maxlength: x; allowed: unicode");
        assert_eq!(r, Rules { min_length: Some(10), allowed: Some(ASCII_PRINTABLE), ..Rules::default() });
        assert_eq!(Rules::parse(""), Rules::default());
        assert_eq!(Rules::parse("required: [abc"), Rules { required: vec![set_of(b"abc")], ..Rules::default() });
        // Repeated and wider required sets go: one character of the narrower satisfies both.
        let r = Rules::parse("required: lower; required: lower; required: lower, upper; required: digit");
        assert_eq!(r.required, vec![LOWER, DIGIT]);
        assert!(contains(SPECIAL, ' ') && contains(SPECIAL, ']') && !contains(SPECIAL, '/'));
    }

    #[test]
    fn every_vendored_rule_parses_and_round_trips() {
        let table = site_rules();
        assert!(table.len() >= 478, "{} site rules", table.len());
        for (host, text) in table {
            let r = Rules::parse(text);
            assert_eq!(Rules::parse(&r.to_string()), r, "{host}: {text} → {r}");
            assert_eq!(r.problem(), None, "{host}: {text}");
            let pw = generate_for(&r, &Passgen::default()).unwrap();
            assert!(satisfies(&r, &pw), "{host}: {text}: {}", *pw);
        }
        assert!(site_rule("apple.com").is_some());
        assert_eq!(site_rule("signin.apple.com"), site_rule("apple.com"), "the registrable domain's rule");
        assert_eq!(site_rule("example.invalid"), None);
    }

    /// The vendored files are the ones the lock file pins.
    #[test]
    fn vendored_files_match_the_lock() {
        use sha2::Digest;
        let lock = include_str!("../../../assets/password-rules/password-rules.lock");
        let files: [(&str, &[u8]); 3] = [
            ("password-rules.json", SITE_RULES_JSON.as_bytes()),
            ("shared-credentials.json", include_bytes!("../../../assets/password-rules/shared-credentials.json")),
            ("LICENSE.md", include_bytes!("../../../assets/password-rules/LICENSE.md")),
        ];
        for (name, bytes) in files {
            let hex: String = sha2::Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect();
            let line = format!("sha256 {hex}  {name}  ");
            assert!(lock.lines().any(|l| l.starts_with(&line)), "{name}: {hex}");
        }
        assert!(lock.contains("commit=f1c27c2bad7f59cfbe6070c60ee52c01bf9e82f9"));
    }

    /// The property loops: 1,000 passwords per sample rule, each satisfies it.
    #[test]
    fn generated_passwords_satisfy_their_rule() {
        let samples = [
            "minlength: 8; maxlength: 12; required: upper; required: lower; required: digit; required: [-~!@#$%^&*()_=+,<.> ];",
            // Real ones from the vendored file.
            "minlength: 8; maxlength: 8; max-consecutive: 3; required: digit; required: upper,lower,[#$+./:=?@[^_|~]];",
            "minlength: 8; maxlength: 16; max-consecutive: 2; required: lower; required: upper; required: digit; required: [-!\"#$%&'()*+,.:;<=>?@[^_`{|}~]];",
            "minlength: 7; maxlength: 19; required: digit; allowed: upper,lower,[-];",
            "minlength: 6; maxlength: 20; required: lower; required: upper; required: digit; required: [-];",
            "minlength: 8; maxlength: 20; required: lower, upper; required: digit; allowed: unicode;",
            // Made up: a tight run limit on a small alphabet, a custom alphabet only, lengths only.
            "minlength: 20; max-consecutive: 1; allowed: [ab];",
            "allowed: [xyz!]; required: [!]; maxlength: 6;",
            "minlength: 30; maxlength: 40;",
        ];
        for text in samples {
            let r = Rules::parse(text);
            assert_eq!(r.problem(), None, "{text}");
            for symbols in [true, false] {
                for i in 0..500 {
                    let pw = generate_for(&r, &prefs(8 + (i % 40), symbols)).unwrap();
                    assert!(satisfies(&r, &pw), "{text}: {}", *pw);
                }
            }
        }
        // The user's length within the rule's range; symbols only when wanted or required.
        let r = Rules::parse("minlength: 8; maxlength: 12; required: lower; required: upper; required: digit;");
        assert_eq!(generate_for(&r, &prefs(20, true)).unwrap().len(), 12);
        let r = Rules::parse("minlength: 30;");
        assert_eq!(generate_for(&r, &prefs(20, true)).unwrap().len(), 30);
        let r = Rules::parse("maxlength: 40; allowed: ascii-printable");
        for _ in 0..200 {
            let pw = generate_for(&r, &prefs(40, false)).unwrap();
            assert!(pw.chars().all(|c| c.is_ascii_alphanumeric()), "{}", *pw);
            let pw = generate_for(&r, &prefs(40, true)).unwrap();
            assert!(!pw.contains(' '), "no space unless a set has nothing else");
        }
        let r = Rules::parse("required: [-]; allowed: lower");
        assert!(generate_for(&r, &prefs(20, false)).unwrap().contains('-'), "a required symbol comes anyway");
    }

    #[test]
    fn runs_are_limited() {
        let r = Rules::parse("minlength: 64; maxlength: 64; max-consecutive: 1; allowed: [ab]; required: [a]");
        for _ in 0..200 {
            let pw = generate_for(&r, &prefs(64, true)).unwrap();
            assert!(*pw == "ab".repeat(32) || *pw == "ba".repeat(32), "{}", *pw);
        }
        assert!(!satisfies(&Rules::parse("max-consecutive: 2"), "aaab"));
        assert!(satisfies(&Rules::parse("max-consecutive: 2"), "aabaa"));
    }

    #[test]
    fn empty_rule_is_the_plain_generator() {
        let pw = generate_for(&Rules::default(), &prefs(20, true)).unwrap();
        assert_eq!(pw.len(), 20);
        assert!(pw.bytes().any(|b| super::super::SYMBOLS.contains(&b)));
    }

    #[test]
    fn merge_takes_the_stricter_limits() {
        let site = Rules::parse("minlength: 8; maxlength: 16; required: lower; required: upper; required: digit;");
        let attr = Rules::parse("minlength: 10; required: [!@#]; allowed: lower, upper, digit");
        let field = Rules { max_length: Some(12), ..Rules::default() };
        // The site permits letters and digits only, the attribute requires a symbol: the
        // site's rule with the field's limits.
        let c = merge(Some(&site), Some(&attr), &field);
        assert_eq!(c.rules, site.and(&field));
        assert_eq!((c.rules.min_length, c.rules.max_length), (Some(8), Some(12)));
        assert!(c.fallback.as_deref().is_some_and(|f| f.contains("using the site's rule and the field's limits")));
        let attr = Rules::parse("minlength: 10; allowed: lower, upper, digit, [!@#]");
        let site_sym = Rules::parse("minlength: 8; required: lower; required: digit; allowed: upper, [!@#$]");
        let c = merge(Some(&site_sym), Some(&attr), &field);
        assert_eq!(c.fallback, None);
        assert_eq!(c.rules.required, vec![LOWER, DIGIT]);
        assert_eq!(c.rules.permitted(), Some(LOWER | UPPER | DIGIT | set_of(b"!@#")));
        for _ in 0..1000 {
            let pw = generate_for(&c.rules, &prefs(20, true)).unwrap();
            assert!(satisfies(&site_sym, &pw) && satisfies(&attr, &pw) && satisfies(&field, &pw), "{}", *pw);
            assert_eq!(pw.len(), 12);
        }
        // A field limit below the site's minimum: the site's rule alone.
        let short = Rules { max_length: Some(6), ..Rules::default() };
        let c = merge(Some(&site), None, &short);
        assert_eq!(c.rules, site);
        assert!(c.fallback.is_some());
        // Nothing at all: the plain generator, quietly.
        assert_eq!(merge(None, None, &Rules::default()), Chosen { rules: Rules::default(), fallback: None });
        // Only the field's limits.
        let c = merge(None, None, &Rules { min_length: Some(9), max_length: Some(9), ..Rules::default() });
        let pw = generate_for(&c.rules, &prefs(20, true)).unwrap();
        assert_eq!(pw.len(), 9);
        assert!(pw.bytes().any(|b| K_UPPER & (1u128 << b) != 0) && pw.bytes().any(|b| K_DIGITS & (1u128 << b) != 0));
    }

    #[test]
    fn rules_for_a_host_and_field() {
        // apple.com has a rule in the vendored file; a field limit narrows it.
        let site = site_rule("apple.com").unwrap();
        let c = rules_for("appleid.apple.com", &FieldAttrs { max_length: 10, ..FieldAttrs::default() });
        assert_eq!(c.rules, site.and(&Rules { max_length: Some(10), ..Rules::default() }));
        let c = rules_for(
            "unknown.example",
            &FieldAttrs { rules: "required: digit; allowed: lower; maxlength: 15".into(), ..FieldAttrs::default() },
        );
        assert_eq!(c.rules.max_length, Some(15));
        let pw = generate_for(&c.rules, &prefs(30, true)).unwrap();
        assert!(pw.len() == 15 && pw.chars().all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit()), "{}", *pw);
        let long = "required: digit; ".repeat(40);
        assert_eq!(
            rules_for("unknown.example", &FieldAttrs { rules: long, ..FieldAttrs::default() }).rules,
            Rules::default()
        );
    }
}
