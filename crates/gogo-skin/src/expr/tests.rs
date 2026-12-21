use std::collections::BTreeMap;

use gogo_contract::{Status, Value};

use super::*;

pub(super) struct S {
    vars: BTreeMap<String, Value>,
    id: Value,
    warn: Value,
    accent: Value,
}

impl Scope for S {
    fn var(&self, n: &str) -> Option<&Value> {
        self.vars.get(n)
    }
    fn param(&self, n: &str) -> Option<&Value> {
        (n == "id").then_some(&self.id)
    }
    fn token(&self, n: &str) -> Option<&Value> {
        match n {
            "warn" => Some(&self.warn),
            "accent" => Some(&self.accent),
            _ => None,
        }
    }
    fn call(&self, n: &str, a: &[&Value]) -> Option<Result<Value, CallError>> {
        match n {
            "game.builds" => {
                assert_eq!(a, &[&Value::Num(7.0)]);
                Some(Ok(Value::List(
                    [3.0, 1.0, 2.0]
                        .iter()
                        .map(|d| {
                            let mut m = BTreeMap::new();
                            m.insert("date".into(), Value::Num(*d));
                            m.insert("installed".into(), Value::Bool(*d > 1.5));
                            Value::Map(m)
                        })
                        .collect(),
                )))
            }
            "numbers" => Some(Ok(Value::List(
                (1..=2500).map(|i| Value::Num(f64::from(i))).collect(),
            ))),
            "tabs" => Some(Ok(Value::List(
                ["a", "b", "c"].iter().map(|s| Value::str(*s)).collect(),
            ))),
            "none" => Some(Ok(Value::List(vec![]))),
            "boom" => Some(Err(CallError::Unavailable)),
            _ => None,
        }
    }
    fn now(&self) -> f64 {
        1_000_000.0
    }
}

pub(super) fn scope() -> S {
    let mut g = BTreeMap::new();
    g.insert("title".into(), Value::str("Hollow Lantern"));
    g.insert("status".into(), Value::str("ready"));
    g.insert("update".into(), Value::Null);
    let mut m = BTreeMap::new();
    m.insert("g".into(), Value::Map(g));
    m.insert("tab".into(), Value::str("b"));
    m.insert("count".into(), Value::Num(3.0));
    S {
        vars: m,
        id: Value::Num(7.0),
        warn: Value::str("#e0a040"),
        accent: Value::Num(1.0),
    }
}

fn ev(src: &str) -> Result<Value, EvalError> {
    let e = parse(src).unwrap();
    let sc = scope();
    eval(&e, &sc).map(std::borrow::Cow::into_owned)
}

fn parse_kind(src: &str) -> ParseErrorKind {
    parse(src).unwrap_err().kind
}

#[test]
fn paths_enums_and_logic() {
    assert_eq!(ev("g.title").unwrap(), Value::str("Hollow Lantern"));
    assert_eq!(
        ev("g.status == ready and not false").unwrap(),
        Value::Bool(true)
    );
    assert_eq!(ev("g.update?.to else '—'").unwrap(), Value::str("—"));
    assert_eq!(
        ev("g.status == ready ? 'a' : 'b'").unwrap(),
        Value::str("a")
    );
    assert_eq!(ev("count > 2 and count <= 3").unwrap(), Value::Bool(true));
    assert_eq!(ev("count != 3 or -count < 0").unwrap(), Value::Bool(true));
}

#[test]
fn typos_are_errors() {
    let e = ev("g.titel").unwrap_err();
    assert!(e.to_string().contains("no field `titel`"), "{e}");
    assert!(ev("g.update.to").is_err());
    assert!(matches!(
        ev("nosuch.fn(1)"),
        Err(EvalError::UnknownCall { .. })
    ));
    assert!(matches!(ev("$nope"), Err(EvalError::UnknownParam(_))));
    assert!(matches!(ev("@nope"), Err(EvalError::UnknownToken(_))));
    assert!(matches!(ev("boom()"), Err(EvalError::Call { .. })));
    assert!(matches!(ev("-g.title"), Err(EvalError::NegNeedsNumber(_))));
    assert!(matches!(ev("g.title < 3"), Err(EvalError::Compare { .. })));
    assert!(parse("a |").is_err());
}

#[test]
fn parse_errors_carry_spans() {
    let e = parse("a | frob").unwrap_err();
    assert_eq!(e.kind, ParseErrorKind::UnknownStage("frob".into()));
    assert_eq!(e.span, Span { offset: 4, len: 4 });
    let e = parse("a +").unwrap_err();
    assert_eq!(e.kind, ParseErrorKind::UnexpectedChar('+'));
    assert_eq!(e.span, Span { offset: 2, len: 1 });
    // Multi-byte characters: offsets are bytes.
    let e = parse("é + 1").unwrap_err();
    assert_eq!(e.span, Span { offset: 3, len: 1 });
    let e = parse("(a").unwrap_err();
    assert_eq!(e.kind, ParseErrorKind::Expected("`)`"));
    assert_eq!(e.span, Span { offset: 2, len: 0 });
    let e = parse("a b").unwrap_err();
    assert!(matches!(e.kind, ParseErrorKind::TrailingInput(_)));
    assert_eq!(e.span, Span { offset: 2, len: 1 });
    assert_eq!(parse_kind("'abc"), ParseErrorKind::UnterminatedString);
    assert_eq!(parse_kind("@"), ParseErrorKind::MissingName('@'));
    assert!(matches!(parse_kind("1.2.3"), ParseErrorKind::BadNumber));
    assert!(matches!(
        parse_kind(&"9".repeat(400)),
        ParseErrorKind::BadNumber
    ));
    // Diagnostics expose the span as a label.
    use miette::Diagnostic;
    let labels: Vec<_> = e.labels().unwrap().collect();
    assert_eq!((labels[0].offset(), labels[0].len()), (2, 1));
}

#[test]
fn pipes() {
    assert_eq!(ev("game.builds($id) | len").unwrap(), Value::Num(3.0));
    assert_eq!(
        ev("game.builds($id) | where installed | len").unwrap(),
        Value::Num(2.0)
    );
    assert_eq!(
        ev("game.builds($id) | sort -date | first.date").unwrap(),
        Value::Num(3.0)
    );
    assert_eq!(
        ev("game.builds($id) | sort date | take 2 | len").unwrap(),
        Value::Num(2.0)
    );
    assert_eq!(
        ev("game.builds($id) | sort date | skip 1 | first.date").unwrap(),
        ev("game.builds($id) | sort date | take 2 | sort -date | first.date").unwrap()
    );
    assert_eq!(
        ev("game.builds($id) | skip 2 | len").unwrap(),
        Value::Num(1.0)
    );
    assert_eq!(
        ev("game.builds($id) | skip 9 | len").unwrap(),
        Value::Num(0.0)
    );
    assert_eq!(
        ev("game.builds($id) | skip (-1) | len").unwrap(),
        Value::Num(3.0)
    );
    assert!(matches!(
        ev("game.builds($id) | skip 'x'"),
        Err(EvalError::StageNeedsNumber { stage: "skip", .. })
    ));
    assert_eq!(ev("g.title | upper").unwrap(), Value::str("HOLLOW LANTERN"));
    assert_eq!(ev("g.title | lower").unwrap(), Value::str("hollow lantern"));
    assert_eq!(ev("none() | first").unwrap(), Value::Null);
    assert_eq!(ev("g.update | len").unwrap(), Value::Num(0.0));
    assert!(matches!(
        ev("g.title | len"),
        Err(EvalError::NeedsList { .. })
    ));
}

#[test]
fn sort_mixed_values_is_total() {
    // Items without the key sort as null, first; no panic on odd data.
    assert_eq!(
        ev("tabs() | sort missing | first").unwrap(),
        Value::str("a")
    );
    assert_eq!(ev("tabs() | sort -missing | len").unwrap(), Value::Num(3.0));
}

#[test]
fn before_and_after() {
    assert_eq!(ev("tabs() | after tab").unwrap(), Value::str("c"));
    assert_eq!(ev("tabs() | before tab").unwrap(), Value::str("a"));
    // Wrap around the ends.
    assert_eq!(ev("tabs() | after 'c'").unwrap(), Value::str("a"));
    assert_eq!(ev("tabs() | before 'a'").unwrap(), Value::str("c"));
    // Not in the list: the first item. Empty list: null.
    assert_eq!(ev("tabs() | after 'zzz'").unwrap(), Value::str("a"));
    assert_eq!(ev("tabs() | before 'zzz'").unwrap(), Value::str("a"));
    assert_eq!(ev("none() | after 'x'").unwrap(), Value::Null);
    assert_eq!(ev("none() | before 'x'").unwrap(), Value::Null);
    assert_eq!(ev("g.update | before 'x'").unwrap(), Value::Null);
}

#[test]
fn lists_are_capped_at_a_thousand() {
    assert_eq!(ev("numbers() | len").unwrap(), Value::Num(2500.0));
    assert_eq!(
        ev("numbers() | take 5000 | len").unwrap(),
        Value::Num(1000.0)
    );
    assert_eq!(ev("numbers() | take 999 | len").unwrap(), Value::Num(999.0));
    assert_eq!(
        ev("numbers() | take 1000 | len").unwrap(),
        Value::Num(1000.0)
    );
    assert_eq!(ev("numbers() | take (-4) | len").unwrap(), Value::Num(0.0));
    assert!(matches!(
        ev("numbers() | take 'x'"),
        Err(EvalError::StageNeedsNumber { stage: "take", .. })
    ));
}

#[test]
fn tokens_and_formatters() {
    assert_eq!(ev("@warn alpha=.55").unwrap(), Value::str("#e0a0408c"));
    assert_eq!(ev("@warn alpha=1").unwrap(), Value::str("#e0a040ff"));
    assert_eq!(ev("@warn").unwrap(), Value::str("#e0a040"));
    assert!(matches!(
        ev("@accent alpha=.5"),
        Err(EvalError::NotAColour(_))
    ));
    assert!(matches!(
        ev("@warn alpha='x'"),
        Err(EvalError::AlphaNotNumber)
    ));
    assert_eq!(ev("fmt.bytes(18600000000)").unwrap(), Value::str("18.6 GB"));
    assert_eq!(ev("fmt.bytes(512)").unwrap(), Value::str("512 B"));
    assert_eq!(ev("fmt.rate(48200000)").unwrap(), Value::str("48.2 MB/s"));
    assert_eq!(
        ev("fmt.date(1763424000)").unwrap(),
        Value::str("2025-11-18")
    );
    assert_eq!(ev("fmt.ago(827200)").unwrap(), Value::str("2 days ago"));
    assert_eq!(ev("fmt.ago(999990)").unwrap(), Value::str("just now"));
    assert_eq!(ev("fmt.ago(996400)").unwrap(), Value::str("1 h ago"));
    assert_eq!(ev("fmt.hours(147600)").unwrap(), Value::str("41 h"));
    for (secs, shown) in [
        (0, "0 min"),
        (1, "1 min"),
        (89, "1 min"),
        (90, "2 min"),
        (1500, "25 min"),
        (3569, "59 min"),
        // 59.5 minutes is an hour, not "60 min".
        (3570, "1 h"),
        (3600, "1 h"),
        (5399, "1 h"),
        (5400, "2 h"),
    ] {
        assert_eq!(
            ev(&format!("fmt.hours({secs})")).unwrap(),
            Value::str(shown),
            "{secs}"
        );
    }
    assert_eq!(ev("fmt.eta(720)").unwrap(), Value::str("12 min left"));
    assert_eq!(ev("fmt.pct(0.62)").unwrap(), Value::str("62%"));
    assert_eq!(ev("fmt.pct(g.update)").unwrap(), Value::Null);
    assert!(matches!(
        ev("fmt.pct('x')"),
        Err(EvalError::FmtNeedsNumber { .. })
    ));
    assert_eq!(
        ev("fmt.label('runtime_install')").unwrap(),
        Value::str("Runtime install")
    );
    assert_eq!(ev("fmt.label(g.update)").unwrap(), Value::Null);
    assert!(matches!(
        ev("fmt.label(3)"),
        Err(EvalError::FmtNeedsText { .. })
    ));
    // Only exactly 1 is singular.
    for (n, said) in [
        ("0", "0 files"),
        ("1", "1 file"),
        ("2", "2 files"),
        ("-1", "-1 files"),
        ("1.5", "1.5 files"),
    ] {
        let call = format!("fmt.count({n}, 'file', 'files')");
        assert_eq!(ev(&call).unwrap(), Value::str(said));
    }
    assert_eq!(
        ev("fmt.count(g.update, 'file', 'files')").unwrap(),
        Value::Null
    );
    assert!(matches!(
        ev("fmt.count('1', 'file', 'files')"),
        Err(EvalError::FmtNeedsNumber { .. })
    ));
    assert!(matches!(
        ev("fmt.count(1, 'file', 2)"),
        Err(EvalError::FmtNeedsText { .. })
    ));
    assert!(matches!(
        ev("fmt.count(1, 'file')"),
        Err(EvalError::Arity { .. })
    ));
    assert!(matches!(ev("fmt.bytes()"), Err(EvalError::Arity { .. })));
    assert!(matches!(
        ev("fmt.bytes(1, 2)"),
        Err(EvalError::Arity { .. })
    ));
    // Extremes don't panic.
    assert_eq!(
        ev("fmt.date(99999999999999999999999999)").unwrap(),
        Value::str("33658-09-27")
    );
    assert_eq!(
        ev("fmt.date(-99999999999999999999999999)").unwrap(),
        Value::str("-29719-04-05")
    );
}

#[test]
fn status_helpers_use_the_contract() {
    assert_eq!(ev("status.word(g.status)").unwrap(), Value::str("Ready"));
    for st in Status::ALL {
        let mut sc = scope();
        sc.vars.insert("s".into(), Value::str(st.name()));
        let tone = parse("status.tone(s)").unwrap();
        assert_eq!(*eval(&tone, &sc).unwrap(), Value::str(st.tone()));
        let word = parse("status.word(s)").unwrap();
        assert!(!eval(&word, &sc).unwrap().display().is_empty());
    }
    // An enum word as a bare name works too.
    assert_eq!(
        ev("status.tone(update_available)").unwrap(),
        Value::str("tone.update")
    );
    assert!(matches!(
        ev("status.tone('installed')"),
        Err(EvalError::UnknownStatus { .. })
    ));
    assert!(matches!(
        ev("status.word(3)"),
        Err(EvalError::UnknownStatus { .. })
    ));
}

#[test]
fn templates() {
    let t = parse_template("Update {g.update?.to} available").unwrap();
    assert!(matches!(t, Template::Interp(ref s) if s.len() == 3));
    assert!(matches!(
        parse_template("{g.title}").unwrap(),
        Template::Expr(_)
    ));
    assert!(matches!(
        parse_template("plain").unwrap(),
        Template::Text(_)
    ));
    assert_eq!(parse_template("").unwrap(), Template::Text(String::new()));
    assert!(parse_template("{oops").is_err());
    assert!(parse(&"a".repeat(MAX_EXPR_LEN + 1)).is_err());
}

#[test]
fn templates_evaluate() {
    let sc = scope();
    let t = parse_template("{g.title} is {g.status | upper}!").unwrap();
    assert_eq!(
        *t.eval(&sc).unwrap(),
        Value::str("Hollow Lantern is READY!")
    );
    let t = parse_template("{count}").unwrap();
    assert_eq!(*t.eval(&sc).unwrap(), Value::Num(3.0));
    let t = parse_template("{'}'} and {\"{\"}").unwrap();
    assert_eq!(*t.eval(&sc).unwrap(), Value::str("} and {"));
    let t = parse_template("n = {count}").unwrap();
    assert!(t.mentions("count") && !t.mentions("g"));
}

#[test]
fn doubled_braces_are_literal() {
    let sc = scope();
    let text = |s: &str| match parse_template(s).unwrap() {
        Template::Text(t) => t,
        other => panic!("{other:?}"),
    };
    assert_eq!(text("{{"), "{");
    assert_eq!(text("}}"), "}");
    assert_eq!(text("{{x}}"), "{x}");
    assert_eq!(text("a {{ b }} c"), "a { b } c");
    assert_eq!(text("{{{{"), "{{");
    let t = parse_template("{{{count}}}").unwrap();
    assert_eq!(*t.eval(&sc).unwrap(), Value::str("{3}"));
    let t = parse_template("{{ {count} }}").unwrap();
    assert_eq!(*t.eval(&sc).unwrap(), Value::str("{ 3 }"));
}

#[test]
fn stray_and_unclosed_braces_are_errors_with_spans() {
    let e = parse_template("ab }").unwrap_err();
    assert_eq!(e.kind, TemplateErrorKind::StrayCloseBrace);
    assert_eq!(e.span, Span { offset: 3, len: 1 });
    let e = parse_template("ab {count").unwrap_err();
    assert_eq!(e.kind, TemplateErrorKind::UnclosedBrace);
    assert_eq!(e.span, Span { offset: 3, len: 1 });
    assert_eq!(
        parse_template("{count}}").unwrap_err().kind,
        TemplateErrorKind::StrayCloseBrace
    );
    // An error inside a hole points into the template text.
    let e = parse_template("héllo {count +}").unwrap_err();
    assert_eq!(
        e.kind,
        TemplateErrorKind::Expr(ParseErrorKind::UnexpectedChar('+'))
    );
    assert_eq!(e.span, Span { offset: 14, len: 1 });
    assert!(e.expr_kind().is_some());
    let e = parse_template("{}").unwrap_err();
    assert_eq!(e.span, Span { offset: 1, len: 0 });
}

#[test]
fn length_limit() {
    let at_limit = format!("'{}'", "x".repeat(MAX_EXPR_LEN - 2));
    assert_eq!(at_limit.chars().count(), MAX_EXPR_LEN);
    assert!(parse(&at_limit).is_ok());
    let over = format!("'{}'", "x".repeat(MAX_EXPR_LEN - 1));
    assert!(matches!(
        parse_kind(&over),
        ParseErrorKind::TooLong { got: 513, max: 512 }
    ));
    // Characters, not bytes: 512 multi-byte characters pass.
    let wide = format!("'{}'", "é".repeat(MAX_EXPR_LEN - 2));
    assert!(wide.len() > MAX_EXPR_LEN);
    assert!(parse(&wide).is_ok());
    // The limit applies to each expression of a template.
    let t = format!("{{{over}}}");
    assert!(matches!(
        parse_template(&t).unwrap_err().kind,
        TemplateErrorKind::Expr(ParseErrorKind::TooLong { .. })
    ));
}

#[test]
fn depth_limit() {
    let parens = |n: usize| format!("{}1{}", "(".repeat(n), ")".repeat(n));
    assert!(parse(&parens(MAX_EXPR_DEPTH - 1)).is_ok());
    assert!(matches!(
        parse_kind(&parens(MAX_EXPR_DEPTH)),
        ParseErrorKind::TooDeep { .. }
    ));
    assert!(parse(&format!("{}a", "not ".repeat(MAX_EXPR_DEPTH - 1))).is_ok());
    assert!(matches!(
        parse_kind(&format!("{}a", "not ".repeat(MAX_EXPR_DEPTH))),
        ParseErrorKind::TooDeep { .. }
    ));
    assert!(matches!(
        parse_kind(&format!("{}1", "-".repeat(MAX_EXPR_DEPTH))),
        ParseErrorKind::TooDeep { .. }
    ));
    assert!(matches!(
        parse_kind(&format!("{}a", "a ? a : ".repeat(MAX_EXPR_DEPTH))),
        ParseErrorKind::TooDeep { .. }
    ));
    assert!(matches!(
        parse_kind(&format!(
            "{}1{}",
            "f(".repeat(MAX_EXPR_DEPTH),
            ")".repeat(MAX_EXPR_DEPTH)
        )),
        ParseErrorKind::TooDeep { .. }
    ));
    // Realistic expressions are nowhere near it.
    assert!(parse("a ? (b ? c : d) : (e and not (f or g))").is_ok());
}

#[test]
fn mentions_finds_variables() {
    let e = parse("value == 'x' ? 1 : 2").unwrap();
    assert!(e.mentions("value") && !e.mentions("on"));
    let e = parse("tabs() | where (value == 1) | take on").unwrap();
    assert!(e.mentions("value") && e.mentions("on"));
    assert!(!parse("$id").unwrap().mentions("id"));
}

#[test]
fn eval_never_reparses() {
    // A string value that looks like an expression stays a string.
    let mut sc = scope();
    sc.vars.insert("x".into(), Value::str("1 +"));
    let x = parse("x").unwrap();
    assert_eq!(*eval(&x, &sc).unwrap(), Value::str("1 +"));
}

#[test]
fn trim_cuts_text_with_an_ellipsis() {
    assert_eq!(
        ev("g.title | trim 20").unwrap(),
        Value::str("Hollow Lantern")
    );
    assert_eq!(
        ev("g.title | trim 14").unwrap(),
        Value::str("Hollow Lantern")
    );
    assert_eq!(ev("g.title | trim 7").unwrap(), Value::str("Hollow…"));
    assert_eq!(ev("g.title | trim 1").unwrap(), Value::str("…"));
    assert_eq!(ev("g.title | trim 0").unwrap(), Value::str(""));
    assert_eq!(ev("g.title | trim (-3)").unwrap(), Value::str(""));
    // Characters, not bytes.
    assert_eq!(ev("'ÄÖÜäöü' | trim 4").unwrap(), Value::str("ÄÖÜ…"));
    assert!(matches!(
        ev("g.title | trim 'x'"),
        Err(EvalError::StageNeedsNumber { stage: "trim", .. })
    ));
}

fn acute(c: char) -> bool {
    c == '\u{301}'
}

/// A stand-in for the host's signs written before a number.
fn sign(c: char) -> bool {
    c == '\u{600}'
}

#[test]
fn trim_does_not_count_isolates_or_cut_a_character_from_what_goes_with_it() {
    let trim = |text: &str, n| eval::trim_text(text, n, acute, sign);
    // The isolate marks of a title are not characters: all of "abcd" fits in 4.
    assert_eq!(trim("\u{2068}ab\u{2069}cd", 4), "\u{2068}ab\u{2069}cd");
    assert_eq!(trim("\u{2068}abcd\u{2069}ef", 3), "\u{2068}ab\u{2069}…");
    // A base keeps its marks, and its joined neighbours are one.
    assert_eq!(trim("ae\u{301}\u{301}xy", 3), "ae\u{301}\u{301}…");
    assert_eq!(trim("abe\u{301}\u{301}x", 3), "ab…");
    let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
    assert_eq!(trim(&format!("a{family}bc"), 3), format!("a{family}…"));
    assert_eq!(trim(&format!("ab{family}"), 3), format!("ab{family}"));
    assert_eq!(trim(&format!("ab{family}cd"), 4), format!("ab{family}…"));
    // Four people are a cluster of 7, just under the cap of 8: still one.
    let family4 = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{200d}\u{1f466}";
    assert_eq!(trim(&format!("a{family4}bc"), 3), format!("a{family4}…"));
    assert_eq!(trim(&format!("ab{family4}"), 3), format!("ab{family4}"));
    // A selector, or a keycap, stays with its character.
    assert_eq!(trim("ab\u{2764}\u{fe0f}c", 4), "ab\u{2764}\u{fe0f}c");
    assert_eq!(trim("abcd\u{2764}\u{fe0f}", 4), "abc…");
    // With no marks known, a mark is a character of its own, as before.
    assert_eq!(
        eval::trim_text("ae\u{301}x", 3, |_| false, |_| false),
        "ae…"
    );
    assert_eq!(trim("abc", 0), "");
}

#[test]
fn trim_keeps_a_sign_with_its_digit() {
    let trim = |text: &str, n| eval::trim_text(text, n, acute, sign);
    // The sign and the digit after it are one: the cut is before both, or after both.
    assert_eq!(trim("ab\u{600}1cd", 3), "ab…");
    assert_eq!(trim("ab\u{600}1cd", 4), "ab\u{600}1…");
    assert_eq!(trim("ab\u{600}1", 4), "ab\u{600}1");
    // When the budget runs out inside a run of signs, none is left at the end.
    let signs = "\u{600}".repeat(1_000);
    let out = trim(&signs, 2);
    assert!(out.ends_with('…') && !out.trim_end_matches('…').ends_with('\u{600}'));
    // With no signs known (no hooks), it is a character of its own, as before.
    assert_eq!(
        eval::trim_text("ab\u{600}1cd", 4, |_| false, |_| false),
        "ab\u{600}…"
    );
}

#[test]
fn trim_has_a_bound_whatever_the_text_holds() {
    let trim = |text: &str, n| eval::trim_text(text, n, acute, sign);
    let bound = |n: usize| 2 * eval::CLUSTER_MAX * (n + 1) + 1;
    // A chain of joined characters is several clusters, not one.
    let chain = "\u{5b57}\u{200d}".repeat(10_000);
    let out = trim(&chain, 20);
    assert!(out.chars().count() <= bound(20), "{}", out.chars().count());
    assert!(out.ends_with('…'));
    // So is a stack of marks, and a run of selectors.
    let stack = format!("e{}", "\u{301}".repeat(100_000));
    let out = trim(&stack, 5);
    assert!(out.chars().count() <= bound(5));
    assert!(out.ends_with('…'));
    let out = trim(&format!("a{}", "\u{fe0f}".repeat(100_000)), 5);
    assert!(out.chars().count() <= bound(5));
    // Isolate marks count as nothing, but a flood of them is cut all the same, and every
    // isolate it opens is closed.
    for mark in ['\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}'] {
        let flood = mark.to_string().repeat(1_000_000);
        let out = trim(&format!("ab{flood}cdefgh"), 4);
        assert!(out.chars().count() <= bound(4), "{mark:?}");
        let (open, close) = out.chars().fold((0_i64, 0_i64), |(o, c), x| match x {
            '\u{2066}'..='\u{2068}' => (o + 1, c),
            '\u{2069}' => (o, c + 1),
            _ => (o, c),
        });
        if mark == '\u{2069}' {
            assert_eq!(open, 0, "{mark:?}");
        } else {
            assert_eq!(open, close, "{mark:?}");
        }
        // The flood ate the budget: the cut came before the fourth visible cluster.
        let shown = out
            .chars()
            .filter(|c| !matches!(c, '\u{2066}'..='\u{2069}'));
        assert!(shown.count() < 4, "{mark:?}");
    }
    // A budget that runs out right after a joiner leaves the joiner before the ellipsis
    // (the isolates the cut opened are closed after it).
    let text = format!("{}a\u{200d}b", "\u{2066}".repeat(38));
    let out = trim(&text, 4);
    assert!(
        out.contains("a\u{200d}\u{2069}") && out.ends_with('…'),
        "{out:?}"
    );
    // Real text is cut as before: the cap is more than any real cluster needs.
    let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{200d}\u{1f466}";
    assert_eq!(trim(&format!("{family}xyz"), 2), format!("{family}…"));
}

#[test]
fn a_sign_behind_an_isolate_mark_is_dropped_at_a_cut() {
    let trim = |text: &str, n| eval::trim_text(text, n, acute, sign);
    // The budget runs out with the sign last before an isolate mark: no sign stays, and
    // the isolate marks do (every opened one is closed).
    let text = format!("{}\u{600}\u{2068}\u{2069}\u{600}b", "\u{2066}".repeat(37));
    let out = trim(&text, 4);
    assert!(!out.contains('\u{600}'), "{out:?}");
    let opens = out
        .chars()
        .filter(|c| matches!(c, '\u{2066}'..='\u{2068}'))
        .count();
    let closes = out.chars().filter(|&c| c == '\u{2069}').count();
    assert_eq!(opens, closes, "{out:?}");
    assert!(out.ends_with('…'));
}

#[test]
fn a_hole_is_isolated_in_drawn_text_and_only_there() {
    let isolate = |t: &str| format!("<{t}>");
    let sc = scope();
    let t = parse_template("Install {g.title} now").unwrap();
    assert_eq!(
        t.eval_drawn(&sc, isolate).unwrap(),
        "Install <Hollow Lantern> now"
    );
    // What the same expression computes, and the text read as data, are as they were.
    assert_eq!(t.eval_text(&sc).unwrap(), "Install Hollow Lantern now");
    assert_eq!(
        *t.eval(&sc).unwrap(),
        Value::str("Install Hollow Lantern now")
    );
    let cmp = parse("g.title == 'Hollow Lantern'").unwrap();
    assert_eq!(*eval(&cmp, &sc).unwrap(), Value::Bool(true));
    // The same inside a text with holes: the comparison, `where`, `trim` and a list item
    // see the value without marks, and only the result is isolated.
    let inside = parse_template(
        "{g.title == 'Hollow Lantern' ? 'same' : 'differs'} {g.title | trim 6} \
         {game.builds(7) | where installed | len} {tabs() | after 'a'}",
    )
    .unwrap();
    assert_eq!(
        inside.eval_drawn(&sc, isolate).unwrap(),
        "<same> <Hollo…> <2> <b>"
    );
    // One hole alone, and plain text, are not wrapped.
    let one = parse_template("{g.title}").unwrap();
    assert_eq!(one.eval_drawn(&sc, isolate).unwrap(), "Hollow Lantern");
    let plain = parse_template("Hollow").unwrap();
    assert_eq!(plain.eval_drawn(&sc, isolate).unwrap(), "Hollow");
}

#[test]
fn comparisons_do_not_chain() {
    assert_eq!(parse_kind("a < b < c"), ParseErrorKind::ChainedComparison);
    assert_eq!(parse_kind("a == b != c"), ParseErrorKind::ChainedComparison);
    assert_eq!(
        parse("a < b < c").unwrap_err().span,
        Span { offset: 6, len: 1 }
    );
    // Parentheses, and `and`/`or` between comparisons, are fine.
    assert!(parse("(a < b) == c").is_ok());
    assert!(parse("a < b and b < c").is_ok());
}

/// The tree of `src` as text, without the spans, so two spellings of one tree compare.
fn tree(src: &str) -> String {
    let mut out = String::new();
    let mut rest = format!("{:?}", parse(src).unwrap());
    while let Some(i) = rest.find(", span: Span {") {
        out.push_str(&rest[..i]);
        let j = rest[i..].find('}').unwrap();
        rest = rest[i + j + 1..].to_string();
    }
    out.push_str(&rest);
    out
}

#[test]
fn the_ternary_is_right_associative() {
    assert_eq!(tree("a ? b : c ? d : e"), tree("a ? b : (c ? d : e)"));
    assert_eq!(ev("false ? 1 : false ? 2 : 3").unwrap(), Value::Num(3.0));
}

#[test]
fn precedence_matches_the_documented_table() {
    // `else` is looser than a pipe, a pipe looser than `or`, `or` looser than `and`.
    assert_eq!(tree("a else b | len"), tree("a else (b | len)"));
    assert_eq!(tree("a or b | len"), tree("(a or b) | len"));
    assert_eq!(tree("a or b and c"), tree("a or (b and c)"));
    assert_eq!(tree("not a == b"), tree("not (a == b)"));
    assert_eq!(tree("-a == b"), tree("(-a) == b"));
}

#[test]
fn nodes_carry_spans() {
    let Expr::Call { span, .. } = parse("  game.builds($id)").unwrap() else {
        panic!("not a call")
    };
    assert_eq!(span, Span { offset: 2, len: 16 });
    let Expr::Field { span, .. } = parse("g.title").unwrap() else {
        panic!("not a field")
    };
    assert_eq!(span, Span { offset: 1, len: 6 });
    let Expr::Field { span, .. } = parse("g?.title").unwrap() else {
        panic!("not a field")
    };
    assert_eq!(span, Span { offset: 1, len: 7 });
    let Expr::Name { span, .. } = parse("  ready").unwrap() else {
        panic!("not a name")
    };
    assert_eq!(span, Span { offset: 2, len: 5 });
}

#[test]
fn eval_errors_carry_spans_and_codes() {
    use miette::Diagnostic;
    let e = ev("g.titel").unwrap_err();
    assert_eq!(e.span(), Some(Span { offset: 1, len: 6 }));
    assert_eq!(
        e.code().map(|c| c.to_string()).as_deref(),
        Some("gogo_skin::eval::no_field")
    );
    assert_eq!(e.labels().map(Iterator::count), Some(1));
    let e = ev("boom()").unwrap_err();
    assert_eq!(e.span(), Some(Span { offset: 0, len: 6 }));
}

#[test]
fn names_lists_bare_names_in_source_order() {
    let e = parse("g.status == ready and tab | where installed").unwrap();
    let got: Vec<_> = e
        .names()
        .iter()
        .map(|n| (n.name, n.in_item_scope))
        .collect();
    assert_eq!(
        got,
        [
            ("g", false),
            ("ready", false),
            ("tab", false),
            ("installed", true)
        ]
    );
    // Sort keys, parameters, tokens and literals are not names.
    let e = parse("$id == 3 and @warn and true and x | sort -date").unwrap();
    assert_eq!(e.names().len(), 1);
    let src = "a ? b : c";
    let e = parse(src).unwrap();
    let spans: Vec<_> = e
        .names()
        .iter()
        .map(|n| &src[n.span.offset..n.span.offset + n.span.len])
        .collect();
    assert_eq!(spans, ["a", "b", "c"]);
}

#[test]
fn eval_lends_what_it_does_not_compute() {
    use std::borrow::Cow;
    let sc = scope();
    let e = parse("g.title").unwrap();
    assert!(matches!(eval(&e, &sc).unwrap(), Cow::Borrowed(_)));
    let e = parse("g.title | upper").unwrap();
    assert!(matches!(eval(&e, &sc).unwrap(), Cow::Owned(_)));
    let t = parse_template("plain").unwrap();
    assert!(matches!(t.eval_text(&sc).unwrap(), Cow::Borrowed("plain")));
    let t = parse_template("{g.title}").unwrap();
    assert!(matches!(t.eval_text(&sc).unwrap(), Cow::Borrowed(_)));
}

#[test]
fn close_of_isolates_survives_trim() {
    // A title the app isolated, cut inside the isolate.
    let cut = ev("'ab \u{2068}cd\u{2066}ef\u{2069}g\u{2069} h' | trim 8").unwrap();
    assert_eq!(cut, Value::str("ab \u{2068}cd\u{2066}ef\u{2069}\u{2069}…"));
    // One already closed gets no more.
    let cut = ev("'\u{2068}ab\u{2069} cdef' | trim 6").unwrap();
    assert_eq!(cut, Value::str("\u{2068}ab\u{2069} cd…"));
}
