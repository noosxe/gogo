//! What assistive technology is told about a node (design 24 §2; design 27 §5.3 on names).

/// What a node is, for assistive technology.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub enum Role {
    /// No semantics of its own. The default; a screen reader skips it.
    #[default]
    Generic,
    /// A set of related nodes.
    Group,
    /// A landmark region of a page.
    Region,
    /// A heading.
    Heading,
    /// Static text.
    Label,
    /// A picture with a text alternative.
    Image,
    /// A button.
    Button,
    /// An on/off control; see [`A11y::checked`].
    Switch,
    /// A select or combo box.
    ComboBox,
    /// The container of a set of tabs.
    TabList,
    /// One tab of a tab list; see [`A11y::selected`].
    Tab,
    /// A button that opens a menu.
    MenuButton,
    /// A table of rows and cells.
    Table,
    /// A row of a table.
    Row,
    /// A cell of a table row.
    Cell,
    /// A live readout, announced when it changes.
    Status,
    /// A progress bar; its value is [`A11y::value`].
    ProgressBar,
    /// An editable text field.
    TextInput,
    /// A list of items.
    List,
    /// One of them.
    ListItem,
    /// The list of actions a menu button opens.
    Menu,
    /// One action of a menu.
    MenuItem,
    /// A list of options one of which is chosen.
    ListBox,
    /// One option of a list; see [`A11y::selected`].
    ListOption,
}

/// A node's accessibility facts. [`Default`] is a plain, unnamed, non-focusable generic
/// node.
#[derive(Debug, Clone, PartialEq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct A11y {
    /// What the node is. Default [`Role::Generic`].
    pub role: Role,
    /// The accessible name. `None`: the node's own text, if any.
    pub name: Option<String>,
    /// The current value as text (a select's choice, a progress percentage).
    pub value: Option<String>,
    /// A text field's selection, as bytes of [`A11y::value`]: the end that stays, then
    /// the caret.
    pub text_selection: Option<(usize, usize)>,
    /// Reachable with the keyboard, in document order.
    pub focusable: bool,
    /// An on/off state. `None`: the node has none.
    pub checked: Option<bool>,
    /// A selected tab, row or option. `None`: the node has no such state.
    pub selected: Option<bool>,
    /// Not operable: it cannot be focused or activated, and is announced as unavailable.
    pub disabled: bool,
    /// The keyboard shortcut announced with the node (`P`, `Enter`).
    pub key: Option<String>,
    /// The skin asks that assistive technology is not told of the node (`a11y-hidden`,
    /// design 26 S14). Only a request: the node is left out of the accessibility tree when
    /// it says nothing, or a control beside it says the same.
    pub hidden: bool,
}

impl A11y {
    /// A focusable node of `role` with a name.
    pub fn control(role: Role, name: impl Into<String>) -> Self {
        A11y {
            role,
            name: Some(name.into()),
            focusable: true,
            ..Self::default()
        }
    }
}
