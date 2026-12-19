//! Server text made fit for a skin: plain, bounded, and without addresses (design 26
//! §3.7).

use gogo::gog::overview::DESCRIPTION_MAX_BYTES;

use crate::plain::{prepended, visible};

/// The longest description a skin gets, in characters.
const DESCRIPTION_MAX: usize = 4000;

/// How much of a description's HTML is read, in bytes: as much as core keeps of one. Real
/// ones are a few tens of KB at most and only [`DESCRIPTION_MAX`] characters are kept, so
/// this is several times what any needs and bounds what a hostile one costs.
const DESCRIPTION_INPUT_MAX: usize = DESCRIPTION_MAX_BYTES;

/// The longest single-line text (a title, a name), in characters.
const LINE_MAX: usize = 200;

/// One line of server text: control characters become spaces, what is left is made
/// [`visible`], and it is cut at a bound.
pub(crate) fn line(text: &str) -> String {
    bounded(text, LINE_MAX)
}

fn bounded(text: &str, max: usize) -> String {
    let flat: String = text
        .chars()
        .map(|c| match c {
            '\u{2028}' | '\u{2029}' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let cut: String = visible(&flat).chars().take(max).collect();
    // A sign written before a number is not left at the cut without its digit.
    cut.trim_end_matches(prepended).trim().to_string()
}

/// The words of a command line as a skin may see them: the value of anything named like
/// a secret is hidden, addresses are scrubbed, home is `~` and any other folder is not
/// shown. A word with a space in it is hidden whole: it can be a script of its own
/// (`sh -c "…"`), whose secrets no rule here would find.
pub(crate) fn words(words: &[String]) -> Vec<String> {
    let home = super::errors::home();
    let mut secret_next = false;
    words
        .iter()
        .map(|word| {
            // A switch after a secret's switch is not its value.
            let hide = std::mem::take(&mut secret_next) && !word.starts_with('-');
            if hide || word.contains(char::is_whitespace) {
                return HIDDEN.to_string();
            }
            match word.split_once('=') {
                Some((name, _)) if is_secret_name(name) => {
                    format!("{}={HIDDEN}", shown(name, home.as_deref()))
                }
                Some((name, value)) => format!(
                    "{}={}",
                    shown(name, home.as_deref()),
                    shown(value, home.as_deref())
                ),
                None => {
                    secret_next = word.starts_with('-') && is_secret_name(word);
                    shown(word, home.as_deref())
                }
            }
        })
        .collect()
}

/// What stands for a secret value.
pub(crate) const HIDDEN: &str = "<hidden>";

/// What stands for a folder that is not shown.
const FOLDER: &str = "custom path";

/// An environment variable's or an option's name that says its value is secret, by the
/// CLI's rule.
pub(crate) fn is_secret_name(name: &str) -> bool {
    let name = visible(name);
    gogo::linuxapp::envargs::is_secret(&name.trim_start_matches('-').replace('-', "_"))
}

/// One value as a skin may see it: an address or a folder outside home is not shown,
/// home is `~` and anything else the scrubber knows is gone.
pub(crate) fn shown(value: &str, home: Option<&str>) -> String {
    // First: a character that draws nothing must not hide an address or a secret from
    // the checks below and then be dropped.
    let value = &visible(value);
    if value.contains("://") {
        return HIDDEN.to_string();
    }
    let mut out = gogo::redact::scrub_text(value);
    if let Some(home) = home {
        out = super::errors::shorten(&out, home);
    }
    if outside(&out) {
        return FOLDER.to_string();
    }
    line(&out)
}

/// Prose (a note, a title): each word as [`shown`] has it.
pub(crate) fn prose(text: &str, home: Option<&str>) -> String {
    let words: Vec<String> = text.split_whitespace().map(|w| shown(w, home)).collect();
    bounded(&words.join(" "), PROSE_MAX)
}

/// The longest note or hint, in characters.
const PROSE_MAX: usize = 1000;

/// One line of core's where a skin can read it and copy it: [`prose`], but a line that
/// names a folder outside home gives way to `instead` as a whole. Word by word, a name
/// with a space in it would leave its tail (`custom path Games/10`). A folder of one
/// part (`/games`) counts too, which [`shown`] takes for a switch.
pub(crate) fn core_line(text: &str, home: Option<&str>, instead: &str) -> String {
    let said = prose(text, home);
    let one_part = said
        .split([
            ';', ',', '"', '\'', '`', '(', ')', '[', ']', '<', '>', '=', ':', ' ',
        ])
        .any(|part| {
            part.strip_prefix('/').is_some_and(|rest| {
                rest.starts_with(|c: char| c.is_alphanumeric() || c == '_' || c == '.')
            })
        });
    if one_part || said.contains(FOLDER) {
        instead.to_string()
    } else {
        said
    }
}

/// Whether `value` names a folder or file of this machine outside home. A Windows
/// path on `C:` is inside the game's own prefix, except a user's folder that may carry
/// this machine's user name; any other drive may be the host's.
fn outside(value: &str) -> bool {
    value
        .split([';', ',', '"', '\'', '`', '(', ')', '=', ' '])
        .any(|part| {
            let part = part.strip_prefix("path:").unwrap_or(part);
            match part.as_bytes() {
                [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic() => {
                    !drive.eq_ignore_ascii_case(&b'c') || a_users_folder(&part[3..])
                }
                // A second slash tells a path from a `/switch`.
                _ => part.split(':').any(|p| {
                    p.starts_with("\\\\") || p.strip_prefix('/').is_some_and(|p| p.contains('/'))
                }),
            }
        })
}

/// Whether `path`, below `C:\`, is a user's folder of another name than Proton's own.
fn a_users_folder(path: &str) -> bool {
    let mut parts = path.split(['/', '\\']).filter(|p| !p.is_empty());
    parts
        .next()
        .is_some_and(|p| p.eq_ignore_ascii_case("users"))
        && parts.next().is_some_and(|user| {
            !user.eq_ignore_ascii_case("steamuser") && !user.eq_ignore_ascii_case("public")
        })
}

/// The store's HTML description as paragraphs of plain text. Tags go, with their
/// attributes (so no link survives as an address); `script` and `style` go with their
/// content; the common entities are read; words that are web addresses are dropped.
pub(crate) fn description(html: &str) -> String {
    let html = &html[..html.floor_char_boundary(DESCRIPTION_INPUT_MAX)];
    // Before the words are looked at, as in [`shown`].
    let text = visible(&unescape(&strip_tags(html)));

    let mut paragraphs = Vec::new();
    for raw in text.split('\n') {
        let words: Vec<&str> = raw
            .split(|c: char| c.is_whitespace() || c.is_control())
            .filter(|w| !w.is_empty() && !w.contains("://") && !w.starts_with("www."))
            .collect();
        if !words.is_empty() {
            paragraphs.push(words.join(" "));
        }
    }
    paragraphs
        .join("\n")
        .chars()
        .take(DESCRIPTION_MAX)
        .collect()
}

/// `html` without its tags, and without what `script` and `style` hold; a tag that breaks
/// a line becomes one. Linear in the input.
fn strip_tags(html: &str) -> String {
    let mut out = String::new();
    let mut rest = html;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        rest = &rest[open + 1..];
        let Some(close) = rest.find('>') else {
            rest = "";
            break;
        };
        let tag = &rest[..close];
        rest = &rest[close + 1..];
        let name: String = tag
            .trim_start_matches('/')
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .collect::<String>()
            .to_ascii_lowercase();
        match name.as_str() {
            "script" | "style" if !tag.starts_with('/') => rest = from_closing_tag(rest, &name),
            "br" | "p" | "div" | "li" | "ul" | "ol" | "h1" | "h2" | "h3" | "h4" => out.push('\n'),
            _ => out.push(' '),
        }
    }
    out.push_str(rest);
    out
}

/// `text` from the first `</name` in it, in any case; nothing when there is none. It reads
/// no further than that and copies nothing, as one is looked for at every such tag.
fn from_closing_tag<'a>(text: &'a str, name: &str) -> &'a str {
    text.match_indices("</")
        .find(|&(at, end)| {
            text.as_bytes()[at + end.len()..]
                .get(..name.len())
                .is_some_and(|found| found.eq_ignore_ascii_case(name.as_bytes()))
        })
        .map_or("", |(at, _)| &text[at..])
}

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        // An entity is short; a lone `&` stays.
        let end = rest.bytes().take(12).position(|b| b == b';');
        let decoded = end.and_then(|end| {
            let name = &rest[1..end];
            let c = match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => ' ',
                "mdash" => '—',
                "ndash" => '–',
                "hellip" => '…',
                "rsquo" => '’',
                "lsquo" => '‘',
                "rdquo" => '”',
                "ldquo" => '“',
                "trade" => '™',
                "reg" => '®',
                "copy" => '©',
                _ => {
                    let number = name.strip_prefix('#')?;
                    let code = match number.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => number.parse().ok()?,
                    };
                    char::from_u32(code)?
                }
            };
            Some((c, end))
        });
        match decoded {
            Some((c, end)) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_skins_value_in_an_error_can_not_forge_a_log_line() {
        // `ui.set` and `nav.go` errors quote what the skin passed.
        let error = gogo_skin::UiStateError::UnknownVar("a\nWARN fake\u{2028}b".into());
        assert!(error.to_string().contains('\n'));
        let logged = crate::core::log_line(&error.to_string());
        assert!(!logged.contains(['\n', '\u{2028}']), "{logged:?}");
        assert!(logged.contains("a WARN fake b"), "{logged:?}");
    }

    #[test]
    fn a_bound_never_cuts_a_sign_from_its_digit() {
        let text = "ab\u{600}12";
        assert_eq!(bounded(text, 3), "ab");
        // The sign goes first, then the space it leaves at the end.
        assert_eq!(bounded("ab \u{600}12", 4), "ab");
        assert_eq!(bounded(text, 4), "ab\u{600}1");
        assert_eq!(bounded(text, 5), text);
    }

    #[test]
    fn options_are_secret_by_the_same_names_as_env_variables() {
        let words = |w: &[&str]| super::words(&w.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(
            words(&[
                "--session-id=abc",
                "--cookie",
                "abc",
                "--license-key=abc",
                "--pass",
                "abc"
            ]),
            [
                "--session-id=<hidden>",
                "--cookie",
                "<hidden>",
                "--license-key=<hidden>",
                "--pass",
                "<hidden>"
            ]
        );
    }

    #[test]
    fn what_skins_read_is_made_plain_before_it_is_checked() {
        assert_eq!(super::line("Ma\u{202e}de\u{200b}\n Up "), "Made  Up");
        assert_eq!(super::line("a\u{2028}b\u{2029}c\u{85}d"), "a b c d");
        // A soft hyphen hides no address.
        assert_eq!(
            super::description("see https:&#173;//example.com/claim"),
            "see"
        );
        // The cut counts what is left.
        assert_eq!(super::line(&format!("{}ab", "\u{200b}".repeat(300))), "ab");
        assert_eq!(
            super::description("<p>Ma\u{2066}de</p><p>Up\u{feff}</p>"),
            "Made\nUp"
        );
        assert_eq!(
            super::description("&#8238;Up https&#8203;://example.com/x"),
            "Up"
        );
        // A character that draws nothing hides no address and no secret's name.
        assert_eq!(
            super::shown("https:\u{200b}//example.com/x", None),
            super::HIDDEN
        );
        assert!(super::is_secret_name("--to\u{200b}ken"));
        let words = ["--pass\u{200d}word".to_string(), "abc".to_string()];
        assert_eq!(super::words(&words), ["--password", "<hidden>"]);
        let shown = crate::core::errors::path("https:\u{2060}//example.com/x?token=abc");
        assert!(!shown.contains("abc"), "{shown}");
        // A path's right-to-left parts keep their order.
        assert_eq!(
            crate::core::errors::path("/g/\u{5d0}/\u{5d1}"),
            "/g/\u{2068}\u{5d0}\u{2069}/\u{2068}\u{5d1}\u{2069}"
        );
    }

    #[test]
    fn a_log_line_has_no_isolates() {
        let error = gogo::macapp::MacAppError::Io(std::io::Error::other("/g/\u{5d0}/\u{5d1}"));
        let logged = crate::core::errors::logged(&error);
        assert!(logged.contains("/g/\u{5d0}/\u{5d1}"), "{logged}");
        assert!(!logged.contains(['\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}']));
        let plain = crate::core::errors::clean("/g/\u{5d0}");
        assert_eq!(plain, "/g/\u{5d0}");
        // And one line: a name with a new line can't forge a line of its own.
        let forged = gogo::macapp::MacAppError::Io(std::io::Error::other("a\nWARN fake"));
        assert!(!crate::core::errors::logged(&forged).contains('\n'));
        assert_eq!(crate::core::errors::log_line("x\ny"), "x y");
        // Every other break is a space.
        for c in ['\r', '\u{2028}', '\u{85}'] {
            let one = crate::core::errors::log_line(&format!("x{c}y"));
            assert_eq!(one, "x y", "{c:?}");
        }
        // What an error view shows is isolated and may hold several lines: the log gets
        // neither.
        let view = crate::core::errors::of_class(
            crate::core::Class::Other,
            "Title",
            "/g/\u{5d0}\u{5d1}\nWARN fake".to_string(),
        );
        assert!(view.message.contains('\u{2068}'), "{:?}", view.message);
        let logged = crate::core::errors::log_line(&view.message);
        assert_eq!(logged, "/g/\u{5d0}\u{5d1} WARN fake");
    }

    #[test]
    fn a_users_folder_in_a_prefix_is_hidden() {
        let shown = |v: &str| super::shown(v, None);
        for hidden in [
            r"C:\users\someone\Saves",
            "c:/Users/someone",
            r"Z:\anything",
        ] {
            assert_eq!(shown(hidden), "custom path", "{hidden}");
        }
        for kept in [
            r"C:\users\steamuser\Saves",
            r"C:\users\Public",
            r"C:\GOG\Game",
            r"C:\users",
        ] {
            assert_eq!(shown(kept), kept);
        }
    }

    #[test]
    fn a_line_of_cores_with_a_folder_outside_home_is_not_shown_at_all() {
        let line = |text: &str| core_line(text, Some("/home/al"), "elsewhere");
        for hidden in [
            "custom Proton at /mnt/disk/My Games/Proton is missing",
            "/games is not there",
            "could not read `/games`.",
            "not mounted: /media",
            r"no such folder D:\Games",
        ] {
            assert_eq!(line(hidden), "elsewhere", "{hidden}");
        }
        for kept in [
            "no build is installed",
            "input / output error, and/or a full disk",
            "/home/al/My Games/10 is missing",
        ] {
            assert_ne!(line(kept), "elsewhere", "{kept}");
        }
    }

    #[test]
    fn command_words_hide_secrets_scripts_and_folders() {
        let words = |w: &[&str]| super::words(&w.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(
            words(&["sh", "-c", "cd /opt/made/up && WINEDEBUG=-all ./run"]),
            ["sh", "-c", "<hidden>"]
        );
        assert_eq!(
            words(&["-c", "curl -u someone:secret x"]),
            ["-c", "<hidden>"]
        );
        assert_eq!(words(&["game --password secret"]), ["<hidden>"]);
        assert_eq!(words(&["/opt/made/run=1"]), ["custom path=1"]);
        assert_eq!(
            words(&["--token", "--windowed", "--token", "secret", "-v"]),
            ["--token", "--windowed", "--token", "<hidden>", "-v"]
        );
    }

    #[test]
    fn html_becomes_paragraphs_without_addresses() {
        let html = r#"<div style="x"><a href="https://example.com/a?token=t"><img src="https://example.com/i.png"></a>
            <p>One &amp; two&#33;</p><script>alert(1)</script><ul><li>Three</li><li>see https://example.com/x</li></ul></div>"#;
        assert_eq!(description(html), "One & two!\nThree\nsee");
    }

    #[test]
    fn many_script_and_style_tags_are_stripped_in_linear_time() {
        // Past the input cap, which would hide a scan that is not linear.
        let mut html = "a<script></script><style></STYLE>b".repeat(200_000);
        html.push_str("<script");
        let (send, stripped) = std::sync::mpsc::channel();
        std::thread::spawn(move || send.send(strip_tags(&html)));
        // Milliseconds when linear, many minutes when each tag copies or rescans the rest.
        let text = stripped
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("tags are stripped in linear time");
        assert_eq!(text.matches('a').count(), 200_000);
        assert_eq!(text.matches('b').count(), 200_000);
    }

    #[test]
    fn script_and_style_end_at_their_closing_tag_or_the_end() {
        assert_eq!(description("a<SCRIPT>x</y></ScRiPt >b"), "a b");
        assert_eq!(description("a<style>p</p></sty</style>b"), "a b");
        for unclosed in ["a <script", "a <script>x", "a <style>x</script> b</"] {
            assert_eq!(description(unclosed), "a", "{unclosed}");
        }
    }

    #[test]
    fn a_description_is_read_up_to_its_cap() {
        let tags = |len: usize| "<i>".repeat(len / 3) + &" ".repeat(len % 3);
        let max = DESCRIPTION_INPUT_MAX;
        assert_eq!(description(&(tags(max - 1) + "ab")), "a");
        // A character across the cap is left out whole.
        assert_eq!(description(&(tags(max - 2) + "a\u{e9}b")), "a");
    }

    #[test]
    fn broken_markup_and_long_text_are_bounded() {
        assert_eq!(description("a <b"), "a");
        assert_eq!(description("a <script> b"), "a");
        assert_eq!(description("& &x; &#999999999;"), "& &x; &#999999999;");
        assert_eq!(description(&"é ".repeat(10_000)).chars().count(), 4000);
        assert_eq!(line(&format!("a\nb{}", "c".repeat(500))).len(), 200);
        // A multi-byte character inside the entity window must not split.
        assert_eq!(description("&éééééééé;"), "&éééééééé;");
    }
}
