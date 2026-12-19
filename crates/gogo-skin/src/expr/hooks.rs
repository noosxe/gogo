//! What the host knows about text that a skin can't: where a right-to-left stretch needs an
//! isolate, and which characters are combining marks. `gogo-skin` carries no Unicode tables
//! of its own; the host passes functions once at start-up.

use std::sync::OnceLock;

/// The text functions of the host.
#[derive(Clone, Copy)]
pub struct TextHooks {
    /// Puts each right-to-left stretch of a text in a bidi isolate. Used where a value
    /// is joined into drawn text.
    pub isolate: fn(&str) -> String,
    /// Whether a character is a combining mark, which `trim` never cuts from the
    /// character before it.
    pub is_mark: fn(char) -> bool,
    /// Whether a character is a sign written before a number (the Arabic number sign
    /// and its kin), which `trim` keeps with the character after it, so a cut never
    /// leaves one without its digit.
    pub is_prefix: fn(char) -> bool,
}

static HOOKS: OnceLock<TextHooks> = OnceLock::new();

/// Sets the host's text functions, once for the process; a later call is ignored.
/// Without them, text is drawn as it is and `trim` knows no marks and no signs.
pub fn set_text_hooks(hooks: TextHooks) {
    let set = *HOOKS.get_or_init(|| hooks);
    // A second call with other functions would be silently ignored: say so in a test.
    debug_assert!(
        std::ptr::fn_addr_eq(set.isolate, hooks.isolate)
            && std::ptr::fn_addr_eq(set.is_mark, hooks.is_mark)
            && std::ptr::fn_addr_eq(set.is_prefix, hooks.is_prefix),
        "the text hooks are set once"
    );
}

pub(crate) fn hooks() -> Option<&'static TextHooks> {
    HOOKS.get()
}
