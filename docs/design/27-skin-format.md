# 27 — Skin format (#520)

Status: **accepted** (2026-11-25). The loader, validator and binder are built
(`gogo-skin`, design 24 §8 stack B, PRs B3b, B3c and B4b), including the check of names,
fields and types against the contract. This is the reference for skin authors.

A skin is a folder of [KDL](https://kdl.dev) v2 files: a declarative tree, styles and
tokens. It is written against the contract (design 26): it binds sources, places app
widgets, and calls actions by name. **It contains no code.** The grammar has nothing to
call except bound actions on input, and nothing to loop over except bounded `each`
(S4, S20).

**Why KDL, and our own tree.**
- KDL reads like a UI tree, has comments, and has a maintained Rust parser (`kdl` 6.7) with
  miette diagnostics.
- An own tree describes *our* model, not a toolkit's. Skins survive a renderer change, and
  every name can be checked against the contract ("unknown field `g.titel`, game.kdl:12").
- XML in the Kodi tradition was the fallback: same engine, wordier.
- A Slint subset was ruled out with Slint itself (design 24 §1).

## 1. Package layout

```
<name>/
  skin.kdl          manifest (§2)
  tokens.kdl        token sets per mode (§3)
  styles.kdl        named styles and state variants (§4)
  components/*.kdl  components (stock ones copied or rebuilt, or the skin's own)
  routes/*.kdl      one file per covered route: game.kdl, library.kdl, …
  assets/           png, svg, otf/ttf
  LICENSE*, LICENCE*, *.txt   licence texts, at the root or in assets/ (never read as skin data)
```

Only these files are read. Asset references are relative to the skin root (S10).

- **What each file holds.** `skin.kdl` one `skin` node; `tokens.kdl` one `tokens "<mode>"`
  block per mode; `styles.kdl` `style` nodes; each file in `components/` `component` nodes;
  `routes/<name>.kdl` exactly one `route "<name>" { … }` node, named like its file.
- **Assets** may sit in sub-folders of `assets/` (`assets/fonts/…`). A reference is the
  path from the skin root: `assets/logo.png`.
- **Licence files.** A font's licence travels with it: `LICENSE*` or `LICENCE*` (any
  extension but kdl, png, svg, otf and ttf, or none; `license.png` is an asset) and `*.txt` may sit at the skin root and anywhere under `assets/`. They are plain text,
  valid UTF-8, at most 64 KiB each. They are never rendered or parsed, and they count
  towards the folder size and the file count (§8). A `.txt`, `LICENSE*` or `LICENCE*` anywhere else
  is a file outside the layout. Bytes that are not UTF-8 are an `asset_text` error; a file
  over 64 KiB is `limit_file`.
- **Anything else is an error** (S10): a file of another type (only KDL, PNG, SVG, OTF and
  TTF, and the licence files above, are allowed), a file outside the layout above, a symbolic link, a path with `..`, an
  absolute path, a backslash or a `:`, a path longer than 200 bytes, a file name that isn't
  UTF-8, and two paths that differ only in ASCII case (`A.png` and `a.png`; other letters
  are compared as they are).
- **Assets are checked by what they are, not by their name:**
  - a **PNG** has the PNG signature and a chunk list that starts with `IHDR` and ends
    exactly at `IEND`, and its header gives a width and a height of at most 4 096 pixels
    each and at most 16 000 000 pixels (16 Mpx) together (§8);
  - an **SVG** is static and refers to nothing outside itself (S10, S11): no `<script>`,
    no event attributes (`onclick`, …), no animation elements, no `<foreignObject>` or
    other embedding, no DOCTYPE or entity declaration. Every `href` and every `url(…)` points
    at a `#fragment` of the same file, and `@import` is refused;
  - an **OTF or TTF** has a TrueType or OpenType header with a table directory that fits.

## 2. Manifest

```kdl
skin "default" {
    title "Default"
    version "1.0.0"
    contract "1.0"
    modes "dark" "light"
    routes "shell" "library" "game" "queue" "settings"
    ui {
        var "tab" type="section" default="overview"
        var "view" type="enum(grid list)" default="grid"
    }
}
```

| Field | Meaning |
|---|---|
| `skin "<name>"` | The folder name and the id. Lowercase, `a-z0-9-`, at most 64 characters. A folder loads only under the name its manifest gives |
| `title` | Shown in the skin picker |
| `version` | The skin's own semver (`MAJOR.MINOR.PATCH`, optional `-pre` and `+build`) |
| `contract` | The contract version it needs, `MAJOR.MINOR` (design 26 §8). It loads when the major is the app's and the minor is not newer (S16) |
| `modes` | Token sets it provides: `dark`, `light`, each at most once, at least one. The first one listed is the skin's own: it is drawn when no mode is asked for, or one the skin lacks |
| `routes` | The routes it covers, each a route of design 26 §6.2 and each with its `routes/<name>.kdl`. The rest fall back per route. A route file that isn't listed isn't loaded, and the loader warns |
| `extends "<skin>"` | Optional. The skin it builds on: routes and components it doesn't define come from that skin before falling back to the default. Parsed, but not used yet: binding falls back to the default skin only (the `extends` lookup is planned) |
| `ui { var … }` | Skin-local state (design 26 §6.4). Types: `bool`, `number`, `enum(a b …)`, `section` (the route's sections). Each `var` has a unique name, `type=` and a `default=` that fits the type: `#true`/`#false`, a number, one of the enum's words, or one of the contract's section names |

`title`, `version`, `contract` and `modes` are required, each is written once, and any
other field is an error.

## 3. Tokens

```kdl
tokens "dark" {
    bg0 "#121314"
    surface "#1f2023"
    accent "#7aa2ff"
    radius.md 8
    space.4 16
    font.body family="Noto Sans" size=14 weight=400
    font.mono family="JetBrains Mono" size=13 weight=400
    led-green "#3cff7a"          // a skin's own token: app widgets ignore it
}
```

- **Names.** The semantic names are in design 26 §6.1. Anything else is the skin's own.
- **References.** A token is referenced as `@name` (`@accent`, `@space.4`). Inside a string
  it is written `"{@warn alpha=.55}"`, which also adjusts alpha.
- **Colours** are `#rrggbb` or `#rrggbbaa` (the short `#rgb` forms aren't accepted). In a
  style or an element's property the word `transparent` is a colour too.
- **Lengths** are logical pixels. HiDPI scaling is the app's. Shape and motion tokens
  (`radius`, `space`, `elevation`, `stroke`) are numbers; `motion.*` are milliseconds.
  `elevation.*` stays a plain number.
- **A token is** a colour, a number, a font (`family=`, `size=`, `weight=`, and for a
  variable family an optional `stretch=`) or an `@ref`. References are followed at load, so
  a reference to another token, or to a field of a type role (`@font.body.size`), reads
  that token's value. A reference to nothing, or a loop of references, is an error.
  `easing.<name>` tokens hold a curve name as text: one of `linear`, `ease`, `ease-in`,
  `ease-out` and `ease-in-out`. Any other word is a load error.
- **Every mode defines the same tokens**, with the same types. The tokens of design 26 §6.1
  are required in every mode, except `tone.queued` and `tone.paused`, which fall back to
  `text-lo` and `warn`. `font.<role>.size` and its siblings are fields of a role, not tokens
  to define.
- **Font families are named as the font files name themselves** (`Noto Sans`,
  `JetBrains Mono`), never by a fontconfig alias. An unknown family is a load error.
- **The bundled families** are Noto Sans (variable on `wght` and `wdth`) and JetBrains Mono (variable on `wght` only,
  so it has no `wdth` axis). A skin
  may ship OTF/TTF files in `assets/`, and the loader checks them as files. In this
  version a `family` must still name a bundled family: reading a family name out of a
  skin's own font needs a font parser, which the loader doesn't have, so a skin's own
  fonts can't be named yet.
- **A change from an earlier prototype:** its skins used `JetBrainsMono Nerd Font`, a patched
  build with extra icon glyphs. The port bundles plain JetBrains Mono instead (decision 10
  in design 24), and the built-in skins' family names change with it.

## 4. Styles and states

```kdl
style "button" {
    h 40; radius 8; padding 0 16; gap 10; weight 600
    border 1 @outline; color @text-hi; fill @surface
    :hover   { fill @raised }
    :pressed { offset 0 1 }
    :focus   { ring 2 @focus }
}
style "primary" { fill @accent; color @on-accent; border 1 @accent }
```

A state beats a base, whichever style holds it (§9.1), so `button`'s `:hover` would
replace `primary`'s fill. A filled button's style therefore has a `:hover` of its own.

- **Applying styles.** `style="button primary"` applies several styles left to right, and
  properties set on the element itself win. A style that is used and not defined is a load
  error.
- **Names.** A style name is lowercase letters, digits, `-`, `_` and `.`, and is defined
  once.
- **States:** `:hover`, `:pressed`, `:focus`, `:on` (toggles, current tab or nav button, highlighted
  row) and `:disabled`. A state holds properties, not states, and is set once per style.
- **Element defaults.** A style named after an element applies to every element of that
  kind (`style "button"`).

Properties:

| Group | Properties |
|---|---|
| Size | `w h min-w max-w min-h max-h size aspect` |
| Flex and grid | `grow shrink gap row-gap direction wrap align align-self justify columns rows col-span` |
| Box | `padding margin inset` (`inset` takes the node out of the flow: see §5.1) |
| Paint | `fill`, `gradient linear <angle> <colours…>` / `gradient radial <colours…>`, `border <w> <colour>`, `border-top/right/bottom/left`, `accent-edge <side> <w> <colour>`, `radius` (1 or 4 numbers), `opacity`, `shape circle\|rect`, `offset <x> <y>`, `ring <w> <colour>` |
| Effects | `shadow inner-shadow glow bloom-text noise scanlines reflection blur-behind` (§6); `effects none` clears every box effect an earlier style set, `shadow none` only shadows, `bloom-text none` the bloom |
| Text | `font family font-size weight stretch tracking line-height color text-align upper text-wrap lines` |
| Hints | `key-hint #true` (show a button's `key=` as a hint chip), `mono-font "<family>"` (the family used for `mono=#true` text below) |

**Values.** Each property takes the values below, and a value of another form or outside
its range is a load error that names the property.
- **Lengths** (`w h min-w … size`, `inset`) are a number, `auto` or a percentage (`50%`).
- **`padding`, `margin`** take 1 value (all sides), 2 (vertical, horizontal) or 4 (top,
  right, bottom, left); `radius` takes 1 or 4; `gap` takes 1 or 2 (row, column);
  `inset` takes 1, 2 or 4.
- **`columns` and `rows`** take a count (`columns 3`: three equal columns) or tracks: a
  number (pixels), `auto` or `<n>fr`. At most 64.
- **Ranges.** A value outside its range is a load error. Lengths and counts are in
  logical pixels unless noted.

  | Property | Range |
  |---|---|
  | `opacity` | 0 to 1 |
  | `weight` | 1 to 1000 |
  | `stretch` | 25 to 200 (100 is normal) |
  | `font-size` | 1 to 1024 |
  | `tracking` | -5 to 5 (em) |
  | `line-height` | 0.5 to 4 (a multiple of the font size) |
  | `aspect` | 0.01 to 100 (width over height) |
  | `grow`, `shrink` | 0 to 1000 |
  | `lines` | a whole number, 1 to 1000 |
  | `col-span` | a whole number, 1 to 64 |
  | `columns`, `rows` | a count of 1 to 64, or 1 to 64 tracks; a track is 0 to 100 000 or `<n>fr` with n above 0 |
  | `padding`, `gap`, `row-gap`, `radius` | 0 to 10 000 |
  | `margin`, `offset` | -10 000 to 10 000 |
  | `w h min-w max-w min-h max-h size`, `inset` | -100 000 to 100 000, `auto`, or a percentage |
  | `border`, `ring`, `accent-edge` width | 0 to 1000 |
  | angles (`gradient linear`, `reflection`) | -3600 to 3600 degrees |

  The effects' ranges are in §6.
- **`font @role`** applies a type role token (family, size and weight); `family` takes a
  bundled family name; `mono-font` the same. A family written out, or a text token
  (`family @easing.x`), is checked against the bundled families at load. A template
  (`family="{…}"`) can't be known then: it is checked when the route is bound, and a
  family that is not bundled fails the route.
- **Colours** are a literal, `transparent`, a colour token, or in a style one
  `"{@token alpha=.5}"`. A style is static: no other `{…}` expression is allowed in one.
  An element's inline properties may be expressions.
- **`stretch` on a family without a `wdth` axis** is an error when the same block sets both. An inherited
  `stretch` is not checked (§5.2).

Layout follows CSS flexbox and grid as implemented by taffy:
- `align` takes `start center end stretch baseline`;
- `justify` takes `start center end between around`;
- **borders take layout space** (CSS `border-box`);
- **position:** every node is in the flow (taffy's static position) unless it sets
  `inset`, which makes it absolutely positioned against its parent. Insets on an in-flow
  node would be ignored, so the loader never produces one.

## 5. Elements

Only the elements below exist. Anything else is a load error.

### 5.1 Layout

| Element | Meaning |
|---|---|
| `column`, `box`, `form` | vertical flex container (`box` is a plain container) |
| `row` | horizontal flex container, items centred |
| `grid` | CSS grid: `columns="1fr 420"` or `columns=3` |
| `layer` | children stacked on top of each other: a one-cell grid (`1fr × 1fr`), every child in the same cell; `inset` children are placed absolutely |
| `scroll` | a vertical scroll container: a column, unless a style says otherwise, whose content is clipped to the inside of its border. It needs a bounded height to scroll (`grow`, `h`, or a parent that gives it one) and keeps a gutter at its right edge for the scrollbar, styled by `scrollbar` and `scrollbar-thumb` (§5.1) |
| `list` | a long list of items of one height, drawn as far as it is seen (§5.4) |
| `outlet` | Only in the `shell` route: where the current route is drawn |
| `spacer`, `divider` | flexible space; a rule |

**Narrow windows.** Most of a page fits a narrow window with flex wrapping. A `row` with `wrap #true` puts what doesn't fit on the next line, and a
column with `w` (its basis), `min-w` and `grow` takes the line's spare room. The default
skin's game Overview is a wrapping row of a main column (at least 360 px) and a 420 px
side column: below about 800 px of pane the side column drops under the main one. A `grid`
with `fr` tracks does not do this: an `fr` track never gets narrower than its content, so
a fixed track beside it pushes the grid out of the pane.

A `list` fits its columns to its width the same way: with `item-w` it puts as many items
side by side as fit, up to its `columns` (§5.4). The default skin's library grid is
`columns=4 item-w=170`: four columns in a wide window, three in big screen, where the
sidebar gives way to a top bar.

**Small windows.** What wrapping can't do, such as turning a sidebar into a top bar, a
skin does by the size of its page: `app.width` and `app.height` (design 26 §3.1), with the
threshold in the skin. Two layouts are two `when` branches; give a control that is in both
the same `id=` so that keyboard focus follows it across a resize (§5.8). A popup that is
open when the window is resized closes. The default skin is compact under
`app.width < 800 or app.height < 500`:

```kdl
let compact="{app.width < 800 or app.height < 500}"
row when="{compact}" { … }
```

**Named groups.** A `column`, `box`, `form`, `row`, `grid` or `layer` with `label=` is
read as one group with that name, so a screen reader says what the block is before its
parts: the default skin names each row of its settings list by key, value, source and
description. Without `label=` a container has no semantics of its own.

**Scrolling.** A `scroll` takes the room it is given however long its content is, so
long content moves inside it instead of being cut off. Its direct children keep their own
height (they don't shrink). As in CSS, a flex container grows to fit its content unless
told otherwise, so every flex container between a `scroll` and the box that bounds it
needs `min-h 0` (the default skin sets it on its frame row), or nothing scrolls. Scroll
containers may nest. The scrollbar is the engine's: its gutter is always reserved, so it
never covers anything, and the thumb is drawn only when there is something to scroll. Two
styles set its look, for the whole skin:

```kdl
style "scrollbar" { w 8; fill @bg1 }           // gutter width (0 to 64) and track
style "scrollbar-thumb" { fill @outline; radius 4 }
```

Without them the gutter is 8 px, the track is not drawn and the thumb is a translucent
grey.

The wheel, the scrollbar, PageUp, PageDown, Home, End and the up and down arrows move the
content, and moving focus brings the control into view (design 25 §4). A container that
holds the `outlet`, or sits inside it, keeps its position per route and parameters, so
going back returns to it; one outside, such as a sidebar, keeps one position everywhere.

### 5.2 Content

| Element | Meaning |
|---|---|
| `text "<template>"` | One line, unless `text-wrap #true` (wraps at word boundaries) or `lines N` with N > 1 (wraps, at most N lines, the last cut with `…`). `lines 1` keeps one line and cuts it with `…` at its box; without `lines` a line wider than its box runs past it. Takes `a11y-hidden` (§5.3) |
| `icon "<name>"` | A vector icon shipped with the engine: `play`, `square`, `circle`, `chevron-down`, `dot`. An unknown name is a load error |
| `art "{g.art.cover}"` | Game art by handle, with `fit="cover"` (default), `"contain"` or `"fill"` (stretch to the box); `label=` names it for screen readers (S14) |
| `image src="assets/x.png"` | A PNG or SVG from the skin folder, by the `src` property: plain text, a path from the skin root that names an asset the skin has. A URL (`https:`, `data:`, any scheme), a path with `..`, or a file that isn't an image is a load error (S10, S11). Needs `label=` (S14), unless `a11y-hidden=#true` (§5.3) |
| `label "<template>"` | Text, like `text` |
| `chip`, `badge` | Small labelled marks, with `tone=` (a word, usually a status or a semantic colour, that picks style variants such as `chip.warn`: §9.1) and `icon=`; read as a label. A `badge` takes `a11y-hidden` (§5.3) |
| `display "<template>"` | Like `chip`, but read as a live status (an LCD-style readout) |
| `dot`, `led` | An 8 px circle; `on="{expr}"` puts it in its `:on` state, and `tone=` picks variants such as `dot.success` like a `chip`'s. A `led` with `label=` is read as an on/off indicator |
| `card`, `module` | A titled panel (`title=`, `link=`, `link-action=`); `module` is the same element under a name that suits instrument-style skins |

- **Text properties are inherited.**
- **Arguments.** `text`, `label`, `icon`, `art`, `display`, `menu`, `item` and `field` take
  one argument; `chip`, `badge` and `button` at most one; `col` one or two; the other
  elements none. An argument is text (a template).
- **Properties.** An element takes the properties its row names, `id`, `style`, `when`,
  `label`, and the style properties of §4 inline. Any other property is a load error that
  names the closest known one.
- **`stretch` (the `wdth` axis) applies only to variable fonts.** On a face without a `wdth`
  axis (JetBrains Mono) it is a load error. An inherited `stretch` stops at a child that
  switches to such a family.

### 5.3 Controls and actions

| Element | Input | Binding |
|---|---|---|
| `button "<label>"` | activate | `action="game.play" args="{$id}"`, plus `icon=`, `key="P"` (a key hint and shortcut), and `on="{expr}"`, which puts the button in its `:on` state: `on="{route.current == library}"` marks the current route of a nav button (design 26 §3.1). `on=` is a testable expression like a toggle's; it is not the input variable `on` of `args` |
| `toggle` | on/off | `on="{expr}"`, `action=…`; `args` may use `on` (the state before the input) |
| `select` | choice | `value="{expr}" options="{list}"`, `action=…`; `args` may use `value` |
| `tabs` | section | `bind="ui.tab" sections="overview builds …"` |
| `menu "<label>" { item … }` | activate | each `item` has its own `action`/`args`; the menu takes `on=` (`:on`, said as selected) and `label=` (its accessible name, in place of the text) |
| `field "<label>" { … }` | — | labels a control (also its accessible name) |

- `action` (and `link-action`) is a plain action name, never a template: `action="{$id}"`
  is an error, so S16 and S21 can be checked at load. The one exception is a component's
  own parameter passed on (`action="{action}"` inside a component that declares `action`):
  each `use` must then give that parameter a plain name, and a template there is an error
  too. It must name an action from design 26
  §4 that a skin may bind. `args` is split at
  whitespace outside `{…}` into terms; a term `name=value` names a parameter; each term is
  a template, parsed at load. The terms are matched to the action's parameters (design 26
  §4): `name=value` by name, the others in order. A parameter that doesn't exist, one given
  twice, one too many and one that is required and missing are errors. Each term is then
  checked against its parameter:
  - a **field** passed where the parameter has a type must have that type;
  - a parameter that names a route, a `ui` variable or a setting key (S21) is written out
    in the skin as a literal, and so is checked at load: a route must be one of design 26
    §6.2, a variable one the manifest declares and a key one a skin may set;
  - a word where the parameter takes a fixed set is one of its words.

  For `nav.go` the terms after the route are the route's parameters (`game {$id} files`):
  its required ones must be there, and a `section` is one of the route's sections.
  An action named by a component's parameter is checked at every `use`: the name that
  `use` gave the parameter, and the term `{param}` as the text it gave, so a key can't be
  smuggled to `settings.set` through a parameter.
- **Popups.** A `menu` and a `select` are one control each on the page; the app draws what
  they open. Binding keeps each item and option for it. An `item` takes `when`, `icon`, and
  `key`, a hint shown beside it that is not a shortcut. An item whose `when` is false is left
  out; one without an `action` is shown and does nothing. A select's options are a list or
  words: an option with an `id` gives that as `value` and shows its `name`. The option the
  select shows is marked current, whatever case it is shown in.
  **A popup's look** is the skin's styles named `popup` (the box), `popup.item`,
  `popup.item.chosen` (the current or highlighted row) and `popup.hint` (design 26 §5):
  fill, border, radius, `shadow`, and the font and colour. Each takes what the one before
  sets, so `popup.item` need only change what differs; `popup` starts from the app's own
  text (14 px). A `popup.item.chosen` with no `fill` is the item's colours swapped, as when
  it is missing. Rows have a fixed 6 px radius, height and padding. The bounds, and the
  checks a look must pass or the app's own is drawn (the loader's report names the one
  that failed, as `popup_look_fallback`), are in design 26 §5. Without a `popup` style the popup is the app's own.
- **Inputs.** `value` belongs to `select` and `on` to `toggle` (and `dot`, `led`). Only
  `toggle` and `select` may use `value` and `on` in `args`; any other element that does is a
  load error.
- **Required.** `toggle` needs `on`, `select` needs `value` and `options`, `tabs` needs
  `bind` and `sections`, `image` needs `src`, `data-table` needs `rows`. A section listed
  twice in `sections` is a load error: each is one tab.
- Every element with an action needs an accessible name (S14), and so does every `art` and
  `image`. The name is the element's own text, a non-empty `label=` or `title=`, or an
  enclosing `field "<label>"`. A `card` or `module` with `link-action` needs `link=` text.
  `tabs` is named by its sections. The app writes each tab's title: `setup` reads "Linux setup" on
  Linux and "Setup" on a Mac.
- **`a11y-hidden=#true`** (S14) keeps a `text`, `badge` or `image` from screen readers; it
  changes nothing that is drawn. It is `#true` or `#false`, never an expression, and on any
  other element it is an unknown property. An `image` with it needs no `label`. The engine
  leaves the node out only when nothing is lost:
  - it has no name (an unlabelled `image`, an empty text); or
  - its name (the text, or the image's `label`) stands, word for word, in the name of the
    control just before or just after it under the same parent. That sibling is a control,
    or holds exactly one (a lamp over a key, say). Case and the punctuation around a word
    are not compared; punctuation on its own (`!`) is never taken as said.

  Otherwise the node is read as if the property weren't there. Inside a control that takes
  its name from its content, the name keeps the text.

  ```kdl
  menu "More" label="More pages, {warned} warnings" id="nav-more" { … }
  badge "{warned}" a11y-hidden=#true
  ```
- `when=` and `ui.set` are the only ways a skin reacts. Nothing fires on load, hover or a
  timer (S4).

### 5.4 `data-table`

A built-in element: the skin owns the columns and cells, and the engine owns the table
structure, row virtualisation and keyboard handling.

```kdl
data-table label="Builds" rows="{game.builds($id) | take 4}" highlight="{row.this_machine}" {
    col "Build" "{row.version}" mono=#true w=fit      // title, cell template
    col "" { badge "Newest" tone="warn" when="{row.newest}" }   // or a cell body
}
```

- Each row is bound to `row`.
- `highlight=` puts a row in its `:on` state.
- Columns without `w=` share the remaining width.
- `w=fit` makes a column as wide as its widest cell (its title and every row drawn), as far
  as the table's room allows. The room is what the table's parent gives it, less what comes
  first: the fixed columns, the gaps, and what the other columns must keep. A column that
  shares the rest keeps its title and the whole of any cell that cannot be cut (a body's
  badges and buttons, text that wraps), and, where a cell's text is cut by `lines=1`, only
  its padding. When the room holds every `fit` column, each gets its widest cell. When it
  doesn't, the `fit` columns give up what is over their title's width, in proportion, and
  below that shrink together. Their text, title included, is cut with `…` at the cell, as
  `lines=1` does, and never runs into the next column; the node keeps the whole text, and
  so does the cell's accessible name. There is no other limit: the table's width is the cap.
  It is for a column with a cell template (a `col` with children is an error at load) and
  measures only the rows drawn, so a virtualised table costs what its window does. A fixed
  `w=` stays fixed. Limits: a `fit` column takes no room in the first pass, so a table that
  takes its width from its content (in a container that shrinks to fit) is not made wider
  by it and its `fit` columns get what the other columns leave; and a table nested in a
  cell takes its room from the first pass, so it can be wider than a cell that then shrank.
- It holds only `col` children, at least one, and `use "data-table"` is an error.
- A `col` has a title and either a cell template or a body, not both; `w=`, `mono=` and
  `lines=1` are its properties.
- `when=` on a `col` leaves the column out of the table, header and cells. It is asked once
  for the table, where `row` is not bound: naming `row` there is an error at load.
- `lines=1` on a `col` with a cell template makes its text one line, cut with `…` at its
  cell, so a long value such as a title never runs into the next column. It is for values
  whose start says enough; without it, the text is whole and may run past its cell. A
  body's elements lay out as their own properties say.
- **Virtualised** when it is inside a `scroll` and the `table-row` style has a fixed height
  (`h` in px): only the rows around what is in view are drawn (below). Its rows then sit
  flush, and each keeps that height.

**`list`.** A long list of items of one height:

```kdl
list "g" in="{games}" columns=4 item-w=170 item-h=348 gap=@space.3 label="Games" {
    use "game-card" game="{g}"
}
```

(The built-in skins' own cards take more parameters: `cover=`, the cover's height, and on
Instrument `tight=`, which lets the card's bottom line wrap.)

- The item is bound to the name, as in `each`. `in=` is one expression.
- `item-h` is the height of a row in px (1 to 10000), and is required. `columns` (default
  1) items sit side by side in a row, in equal widths; `gap` spaces rows and columns.
- `item-w` (1 to 10000 px) makes `columns` a most: the list puts as many items side by
  side as fit its content width, each at least `item-w` wide with `gap` between them,
  and at least one. The width is the one the list had in the last layout; until it has
  one, it binds `columns`, and the app binds it again once it is laid out, in the same
  frame. A count change moves in one direction only: more columns never make a list
  narrower (its items have no width of their own and the scrollbar's gutter is always
  kept), so a list that gains columns keeps them, and one that loses columns can only
  lose more. The count therefore settles within `columns` binds. The widths carry over
  from frame to frame, and the app's cap on binds per frame still holds; a list whose
  width does not follow its content (one that fills its parent, as the default skin's
  grid does) settles in one bind.
- Each item's content sits in a box that height; what is taller is clipped.
- A `list` can't be inside another list's item, and a `data-table` there is not
  virtualised.

**Virtualised lists.** Inside a `scroll`, a `list` (and a table as above) draws the rows
in view, three more on each side, the first and the last row, and the focused item with
its neighbours; empty space stands for the rest, so the scrollbar covers the whole list.
The cost of a frame follows the window's size, not the list's length. It holds up to
**100 000** items. Keys are by an item's place in the whole list, so focus stays on it as
the list scrolls. Tab never skips items that aren't drawn yet, and a `key=` shortcut works
only on what is drawn and seen. Outside a `scroll`, a list is drawn whole, up to the cap
of §8.

### 5.5 App widgets

App widgets (design 26 §5) are placed by name. Depth-B widgets take parts and variants:

```kdl
plan-card for="game.update" args="{$id}" placement="inline" labels="verb" layout="stacked" markers="number" {
    part "frame" style="plan-frame"
    part "badge" hidden=#true          // only optional parts can be hidden
}
env-table game="{$id}" row-actions="menu" title="Environment"
```

- **A part's own style.** `env-table` also takes the style named `<widget>.<part>` (`style
  "env-table.row"`) for each part, with or without a `part` element; the `part`'s styles
  and properties come after it. Its `reveal`, `value` and `masked` parts take only
  paint and font (design 26 §5).
- **Checked against the contract.** Part names and variant values are checked, and an
  unknown one is a load error.
- **Variant names belong to their widget.** `layout` on `plan-card` (`stacked`, `side`)
  and `layout` on `picker` (`list`, `grid`, `keys`) are two different variants, each
  checked against its own widget's values.
- **What can't be hidden.** Hiding a non-optional part, the plan card's `footnote` or
  `confirm` included, is a load error (S5).
- **What the element's own styles place.** An app widget takes no style property written
  on it, but a style named after it (`style "plan-card"`) or a `style=` reaches the
  element. At bind, of those only `grow`, `shrink`, `align-self`, `col-span` and a
  `margin` that is not negative reach the widget's node: it can be placed in its slot,
  not hidden, moved, shrunk or drawn over. The size, `inset`, `opacity`, `offset`, `fill`,
  border, `ring`, `shape`, padding, gaps and every effect (`shadow`, `glow`, `blur-behind`,
  `noise`, `scanlines`, `reflection`) a style gives the element are dropped there. What a
  skin changes about the widget is its parts' styles and the semantic tokens (design 26
  §5).
- **Depth-A widgets** (`confirm-destructive`, `secret-input`, `focus-ring`) take no parts.
  Skins reach them only through tokens, and writing one as an element is a load error.
- **Where parts go.** `part` goes only inside a depth-B widget, and a depth-B widget holds
  only `part`s. The loader resolves each part name, variant value and `placement` to the
  contract's entry and keeps it in the tree.

### 5.6 Progress

`box style="bar-fill" progress="{job.fraction}"` sets the fill's width to that share of
its track.
- The value must be between 0 and 1. A value up to 0.000001 outside it, which a ratio of
  two sums can give by rounding, counts as the end it is next to; anything further, or
  not a number, fails the route at bind.
- The node is marked, so live progress can find it without a full re-bind (design 25 §3).

### 5.7 Components

```kdl
component "summary-tile" params="mark tone title sub link action args" {
    row style="tile" { text "{title}" style="tile-title"; text "{sub}" when="{sub}" }
}
```

- **Using one.** `use "summary-tile" title="…"` instantiates a component, and parameters
  are bound like `let` values. A parameter a `use` leaves out is null, so `when="{param}"`
  is allowed on any parameter. A component the skin doesn't define, or a parameter it
  doesn't declare, is a load error; `when=` and `id=` work on any `use`. A parameter name
  is lowercase letters, digits and `_`, and `when` and `id` are reserved.
- **Forwarding `args`.** A bare `{p}` term in an action's `args`, where `p` is a parameter
  of the component, stands for the terms the `use` wrote for `p`, and they are checked
  against the action's parameters as if written there: `use "tile" action="dlc.add"
  args="{$id} all"` checks `id` and `dlc`. What the check records is the spliced list of
  terms, with each matched parameter pointing into it, so binding never splits a forwarded
  `args` again. A parameter that is missing is reported at the `args` of the `use`.
  - Only a bare `{p}` is spliced. `{p}x`, `"{p} {q}"` and `{p.x}` stay dynamic, so a
    position that must be a literal (a route, a `ui` variable, a settings key, a section)
    rejects them, even when the `use` wrote a literal there.
  - `name={p}` takes the one unnamed term the `use` gave for `p`. If it gave several
    terms, or a named one, there is no single value for `name`, and that is an error at the
    `use`. `name={p}x` is not spliced.
  - A parameter given as plain text, such as `k="gui.mode dark"`, is one term and is
    never split at spaces.
  - A `let` or `each` over `p` hides the parameter, so there is nothing to splice; the
    other parameters still are.
  - The terms are evaluated where the `use` is, with the variables in scope there. Two
    levels work the same way, with terms added around `{args}` at each level: a component
    may pass `action="{action}" args="{args} extra"` on in its own `use` of another
    component, and what the first `use` wrote is checked against the action at the end of
    the chain.
- **No loops.** Components that use each other, or themselves, are a load error (S20), also
  when each passes `action` and `args` on to the other. A
  component or route whose uses, once expanded, pass the node or depth limits of §8 is too.
- **Borrowing from the default skin.** `use default "game.builds"` embeds a named fragment
  of the default skin (design 26 §8). A fragment is a component of the default skin, and
  a component's name may contain a `.` so that the fragments of a route group together
  (`game.builds`, `game.saves-summary`). The fragment name may be a template
  (`use default "game.{ui.tab}"`), evaluated when the route is bound. At load, what is
  checked is the form (`default` and one fragment name) and the `when=` and `id=`
  expressions on the `use`: the default skin isn't there yet.
  - **At bind**, the fragment is looked up in the default skin (an error when it has no
    such component, or there is no default skin), then checked against the *borrowing*
    skin's manifest with the loader's own rules: its `ui.*` variables and enum words
    (statuses, tones, sections, the words of the skin's own `enum` variables) are the
    borrowing skin's, so a missing variable is `unknown_field` and a word that is not
    one is `unknown_name`. A fragment that fails fails the route, which falls back.
  - The check covers the whole fragment: every component its `use`s lead to, at any depth,
    is checked the same way. The result is kept for the borrowing skin, so a fragment is
    checked once, not at every bind.
  - It then draws with the default skin's styles and components, the active skin's tokens,
    and the borrowing skin's `ui` state.
- **Stock components** (design 26 §5, depth C) ship with the default skin, and a skin may
  copy or replace them.

### 5.8 Binding and control flow

| Form | Meaning |
|---|---|
| `let g="{game($id)}"` | Names a source or value for the rest of the block |
| `when="{expr}"` | Draws the element only when the expression is true |
| `each "s" in="{list}" { … }` | One copy per item, at most the repeat limit (§8) |
| `switch "{expr}" { case "a" { … } else { … } }` | Picks the first `case` whose string equals the expression's value as text (exact, case-sensitive), else the `else` branch, else nothing |
| `id="…"` | A stable id for tests, the inspector and focus restore: letters, digits and `_-.:`. Focus stays on a control by its place in the tree; when that place is gone (another `when` branch, another layout), it goes to the control with the same `id`, if exactly one had it before and exactly one has it now |

- **`each`** takes one variable name and `in="{expr}"`, and only an expression: a literal or
  a missing `in` is a load error (S20). It is the only loop in the format.
- **`case`** takes one plain string, written as a KDL string (`case "overview"`). It is
  compared with the `switch` value as text, so `case "1"` matches the number 1. A number or
  a template isn't a `case` value. `else` takes no arguments and comes last, once. A `switch` holds only `case` and `else`
  children: a `case` after the `else`, a second `else`, an `else` with arguments, and any
  other child are load errors. A `case` equal to an earlier one can never match, and the
  loader warns.
- **`let`** takes `name="{…}"` properties, each a lowercase name, bound once.

## 6. Effects

A fixed list that every renderer draws the same way (design 28). Skins can't supply
shaders.

| Effect | Syntax (example) | Units and rules |
|---|---|---|
| `shadow` | `shadow 0 6 18 "#00000066" [spread]` (x, y, blur, colour, optional spread in px; repeatable) | CSS blur radius r: a Gaussian with σ = r / 2. Offsets and spread are -10 000 to 10 000, blur 0 to 10 000 |
| `inner-shadow` | `inner-shadow 0 1 4 "#00000088"` (x, y, blur, colour) | as `shadow`, drawn inside the box |
| `glow` | `glow 6 "{@led alpha=.8}" 18 "{@led alpha=.35}"` (radius and colour pairs, 1 to 4) | each layer σ = r / 2; a radius is 0 to 10 000 |
| `bloom-text` | `bloom-text 8 "{@accent alpha=.6}"` | Lights **text only**, for the text runs under the node that sets it; inherited like a text property. σ = r / 2; the radius is 0 to 10 000 |
| `gradient` | `gradient linear 180 @bg1 @bg0` or `gradient radial @a @b` | a fill; 2 to 8 colour stops evenly spaced, in order |
| `noise` | `noise 0.06 [seed]` | a tiled grain at that opacity (0 to 1); the optional whole-number seed (0 to 4 294 967 295, default 7) picks the pattern |
| `scanlines` | `scanlines 3 0.18` (period in px, alpha) | horizontal black lines at that alpha (0 to 1), one every `period` px (1 to 1000), clipped to the box |
| `reflection` | `reflection 120 0.14` (angle in degrees, alpha) | a glass sheen over the box: a white linear gradient at that angle, from `alpha` (0 to 1) fading to nothing before the middle; the angle is -3600 to 3600. Not a mirror; a mirrored copy may be added later as a separate effect |
| `blur-behind` | `blur-behind 12` | CSS `backdrop-filter: blur(r)`: σ = r; the radius is 0 to 1000. Use sparingly: it is the most expensive effect |

- **Argument forms** are the ones in the table, checked at load: the count, the numbers and
  their ranges, and the colours (a literal, `transparent`, a colour token, or one
  `"{@token alpha=…}"`). Anything else is a load error that names the effect. A KDL number
  can't start with `.`, so write `0.06`, not `.06`; inside a `"{…}"` string `alpha=.55` is
  fine.
- **Clearing.** `effects none` clears every box effect an earlier style set, `shadow none` only
  shadows, `bloom-text none` the bloom. Every effect but `shadow` is set once per block; a
  second one wins and the loader warns.
- **Reduced motion.** Under reduced motion, transforms and loops are removed and fades are
  capped at 150 ms (S15). Whether it is on is the effective value, the user's choice, else
  the desktop's preference: `app.reduced_motion` (design 25 §9).
- **Motion declarations** (`motion "led" { on-change duration=120 easing="ease-out" }`):
  **planned**: nothing handles them yet. When they land, they take only values
  from the motion tokens' ranges.

## 7. Expressions

A string with `{…}` inside is interpolated. A property value that is a single `{…}` is an
expression. When an interpolated text is drawn, the app puts each right-to-left value in
an isolate so it can't reorder the words and digits next to it (design 26 §3.7, item 7);
a text that is one `{x}` alone, or a value a `let` or a component parameter carries and
the skin draws bare, is not isolated, and a skin that joins such a value with other text
should interpolate it there.

| Form | Example | Notes |
|---|---|---|
| field path | `g.title`, `run.galaxy.state` | names come from `let`, parameters and sources |
| optional | `g.update?.to else "—"` | `else` gives a default when the value is null |
| compare, logic | `g.status == ready and not g.running` | enum values are bare words |
| ternary | `s.kind == auto ? "auto" : "manual"` | |
| list pipes | `game.builds($id) \| sort -date \| take 4` | also `where`, `skip n` (the list without its first n items), `len`, `first`, `upper`, `lower`, `trim n` (at most n drawn characters, an ellipsis last when cut. A drawn character is a character with its combining marks, variation selectors and joined sequence, up to 8 characters of them, so the cut never splits an emoji family or a letter from its accents. Not kept together: skin-tone modifiers, regional-indicator pairs, a virama's conjunct and Hangul jamo. A sign written before a number (the Arabic number sign and its kin) is kept with the character after it. A bidi isolate mark is not counted, and one the cut leaves open is closed before the ellipsis. A flood of isolate marks uses up the budget, so the cut can come before n drawn characters; and then it is made where the budget ended, so it can leave a zero-width joiner or a mark before the ellipsis. The result is never longer than 16 × (n + 1) + 1 characters), `before x`, `after x` |
| formatters | `fmt.bytes(x)`, `fmt.ago(t)`, `fmt.count(n, 'file', 'files')` | the fixed list in design 26 §2. `fmt.count` gives the number and the first word when it is 1, else the second |
| status helpers | `status.word(s)`, `status.tone(s)` | |
| tokens | `@accent` | |
| route parameters | `$id` | an optional parameter of the route (design 26 §6.2) that wasn't given is null; any other missing one fails |

- **`before x` / `after x`** give the item before or after `x` in the list, wrapping
  around at the ends (cycling through tabs or modes). If `x` isn't in the list they give
  the first item, and on an empty list null.
- **Braces in text.** Every `{` in a template opens an expression, up to the first `}`
  outside a quoted string. `{{` and `}}` stand for a literal `{` and `}`: `"{{x}}"` is the
  text `{x}`. A lone `}` outside an expression, or a `{` that is never closed, is a load
  error that points at the brace.
- **Parsed once.** Every template and expression is parsed at load (§9 step 3) and the
  tree is kept; evaluating never parses text. That includes action arguments. A syntax
  error in one is reported at its place inside the string.

### Grammar

Loosest binding first. Operators on one row bind equally; "left" and "right" give the
association.

| Level | Form | Association |
|---|---|---|
| 1 | `c ? a : b` | right: `a ? b : c ? d : e` is `a ? b : (c ? d : e)` |
| 2 | `a else b` | left |
| 3 | `x \| stage …` | left; a stage may be followed by `.field` |
| 4 | `a or b` | left |
| 5 | `a and b` | left |
| 6 | `not a` | prefix |
| 7 | `==` `!=` `<` `<=` `>` `>=` | none: `a < b < c` is a load error, write `(a < b) and (b < c)` |
| 8 | `-a` | prefix |
| 9 | `.field`, `?.field`, `name.path(args)` | left |
| 10 | literals, names, `$param`, `@token`, `( … )` | |

- A pipe is looser than `or`, so `a or b | len` is `(a or b) | len`. `not` is looser
  than a comparison, so `not a == b` is `not (a == b)`.
- Special syntax: `sort key.path` and `sort -key.path` (the key is a field path, not an
  expression), and `@token alpha=x`, where `x` is a number expression.
- `true`, `false` and `null` are literals. Numbers, `'…'` and `"…"` strings are literals
  too; a string has no escapes.

### Names

A bare name that is an operand of `==` or `!=` and is a word of rule 3 below is that
word, unless a variable has the name (rule 1). So `route.current == library` compares
with the word `library`, never with the `library` source of the same name. The loader
settles this once, and binding never asks the app for the word. Everywhere else the name
resolves as follows, so `library | len` and `each "g" in="{library}"` read the source.

- Where the other side has a known set of values, the word (or a quoted text) must be one
  of them: `route.current == ready` and `route.current == 'libary'` are load errors, and
  so is comparing a number, a boolean or a list with a word.
- Inside a `where` over items of unknown type, a word that is also a source could be a
  field, so it is a load error; quote it (`kind == 'queue'`).
- A word with a hyphen (`sign-in`) is not a name; quote it.

A bare name resolves in this order:

1. a **variable**, when one is bound by that name: a `let`, a parameter, an `each`
   variable, a `data-table`'s `row`, an input variable (`value`, `on`), or, inside a
   `where` predicate, a field of the item;
2. a **source** that takes no argument (`ui`, `app`, `account`, `queue.summary`, …);
3. otherwise it must be an **enum word of the contract**: a status (design 26 §2), an OS,
   or a word of the fixed set of a field in design 26 §3 (`ready`, `linux`, …), and also a
   word of one of the skin's own `enum` variables and a route section name. It is the text
   of that word, so `g.status == ready` compares the status with `ready`;
4. anything else is a load error, "unknown name", pointing at the name.

The loader checks every name of every expression (§9) against the variables in scope at
that point. A `where` predicate also accepts the fields of the list's items; when the
type of the list is unknown, it accepts any name. The first name of a field path is a
variable or a source, never a word: `game.title` without `($id)` is an unknown name. A
source's name may have a dot (`library.stats`); the loader reads `library.stats.count` as
that source and the field `count`.

A source call is checked too: the source must exist, can't be one that reaches a skin
only through an app widget (`job.log`), and takes the number of arguments it declares.
A formatter or status helper has a signature, checked the same way (below).

### What the loader checks

- **Every name**, as above.
- **Every field path**, from its root: a source, a `let`, an `each` item, a `data-table`
  `row`, `ui` (the manifest's variables) or a component parameter. Each step is looked up
  in the type of the step before (design 26 §3), looking through `Option`; the fields of a
  `sort` key are checked the same way. An unknown field is a load error that lists the
  record's fields (design 26 S16). A value with no fields (text, a number, an opaque value
  an app widget draws) has none to name. A value whose type the loader can't tell, such
  as a computed one, ends the check of its path without an error.
  A path into a parameter is checked at each use of the component, with the type of the
  argument given there (if known); the finding points at that argument and says where the
  path is.
- **Types where an element needs one,** when the loader knows the type of the expression:
  - `when`, `on` and `highlight` take a `Bool`, something that may be null, or a list
    (empty or not). A component parameter counts as something that may be null, since a
    `use` can leave it out;
  - `each` and `rows` take a list;
  - `progress` takes a `Fraction`;
  - an action argument that is a plain field path takes the type of that action's
    parameter (design 26 §4); a computed value (`not on`, `a ? b : c`) is not checked.
- **Helper calls.** Each formatter and status helper takes a set number of arguments, and
  each argument a kind, looking through `Option`:
  - `fmt.bytes`, `rate`, `hours`, `pct`, `date`, `eta`, `ago` and the first argument of
    `fmt.count` take any numeric type (`Number`, `Bytes`, `Time`, `Duration`, `Fraction`):
    the unit is not checked;
  - `fmt.label` and the two words of `fmt.count` take any value that is a string when it
    is evaluated: `Text`, a set of words, `Status`, `Os`, `RichText`, `Color`, `Image`,
    `GameId`, `JobId`;
  - `status.word` and `status.tone` take a status, text, or a set of words that holds a
    status; a written word that is no status is an error.
  A masked value is refused by all of them: once hidden, it is no string.
  A setting's value (text or a number) fits any of them. A type the loader can't tell
  passes.
- **What the clipboard takes** (design 26 §4.1). The argument of `clipboard.copy` is a
  name, or fields of one (`?.` too): `{g.slug}`, `{account.username}`, or `{v}` where `v`
  stands for such a path. A literal, a template, a call (`{game($id).slug}`: bind it with
  a `let` first), an operator, `else`, `? :`, a pipe, a route parameter or an input
  variable written there is a load error, and so is a field the list does not have.
  - The loader follows where each value comes from: a source, then field access, a `let`
    that is one expression, `each`, `row`, `where`, `sort`, `take`, `skip`, `first`, a component
    parameter and forwarded `args`. A value that passed through `else`, `? :`, `before`,
    `after`, any other operator, formatter or text pipe, or a template with text around
    it, is no longer the app's, and nothing under it can be copied.
  - In a component, a path that starts at a parameter is decided at each `use`, with what
    is given there. A property a `use` sets twice counts as the last one.
  - A borrowed default fragment can't copy at all: `clipboard.copy` in its text, or in a
    component it leads to, fails the binding of the route, whether the action is written
    there or comes in through a parameter. The loader never follows a `use default`, so
    it can't check what the borrower gives it.
  - This is the one check an unknown fails: what the loader can't trace it refuses.
- **Everything else is typed when it is evaluated** (below). Full type inference is
  planned (#564).

### Failures

`eval` returns a result. A failure at run time fails the binding of the route that
evaluated the expression, and the route falls back (design 26 §8). Once the loader's
checks pass, these can still fail, because they depend on the data:

- a field of a null, without `?.` (`g.update.to` when `update` is null);
- a field that a record does not have, or a field of a value that has none;
- a call that returns an error, or a source the app cannot answer;
- a type mismatch the load-time checks don't cover: `-x` on text, `fmt.bytes(x)` on a
  value the loader couldn't type that turns out to be text,
  `take n` or `skip n` with a non-number, `<` between a number and text, an `alpha=` that is not a
  number, a status helper on a text that is not a status;
- a list stage (`sort`, `where`, `take`, …) on a value that is not a list or null.
- an action argument a component receives as an optional field: a required parameter given
  a field that may be null passes the load check (the type is right) but fails when the
  action is bound, if the field is null.

Every evaluation ends: there is no assignment, no user function and no I/O, and the only
loops are pipe stages over a list the app hands in.

## 8. Limits

**Static limits** are checked at load. A skin that exceeds one fails to load, and the
default skin is used (S12).

| Limit | Value |
|---|---|
| One KDL file | 256 KiB |
| Nodes per skin | 20 000 |
| KDL node nesting depth | 48 |
| Files in the package | 1 024 |
| Expression length | 512 characters |
| Expression depth | 32 |
| One PNG / SVG / font file | 4 MiB / 512 KiB / 8 MiB |
| One licence file (`LICENSE*`, `LICENCE*`, `*.txt`) | 64 KiB, valid UTF-8 |
| PNG width and height | 4 096 px each |
| PNG width × height | 16 Mpx (16 000 000 pixels) |
| Whole skin folder | 32 MiB |

- **Nodes** count over every KDL file of the skin. **KDL node nesting depth** counts the
  levels of nested nodes, a file's top-level node being level 1.
- **Expansion.** A `use` stands for its component's nodes and levels, so a component or a
  route whose expanded tree passes the node or depth limit fails the skin.
- **Paths** are at most 200 bytes. A file over its size limit is refused unread, and a
  folder holding more entries than the file limit stops the walk there.
- **SVG text.** `&#` character references are refused in attribute values and in
  `<style>` text, so a name can't be spelled in a way the check does not see.
- **Zip import.** The loader sees only the files it is given and their sizes. A caller of
  `SkinPackage::from_files` that unpacks a zip must bound the decompression itself (total
  size, entry count and ratio) before it hands the bytes over. The importer (§10) does,
  with these limits besides the ones above:

| An archive | Limit |
|---|---|
| Its own size | 32 MiB |
| Entries, folders counted | 2 048 |
| Folders a file sits in | 8 |
| Growth of an entry larger than 64 KiB when unpacked | 200 times its packed size |

The asset sizes are the ones the loader checks. A PNG up to 4 MiB holds a full-screen
background, an SVG up to 512 KiB a detailed illustration, and a font up to 8 MiB a full CJK
family.

**Expression depth** counts the levels of one expression's tree, the root as level 1:
every operator, field access, call, pipe stage, `else` and `?:` adds a level over its
operands, so `a | len | len` and `a.b.c` are three levels deep, and a parenthesis counts
too. It is a different limit from the node nesting depth, which counts how deep KDL nodes
sit inside one another in a file. An expression deeper than 32 levels is a load error, so
the parser, the evaluator and everything that walks the tree stay within a known stack
use.

**Work at bind is bounded too.** A bind takes at most **500 000 steps**: each element it
meets and each item of an `each` or `data-table` is one. A route that needs more, say
three nested `each`es over lists of 1 000 whose bodies draw nothing, fails to bind (and so
falls back) instead of running for as long as the data allows. The node and depth limits of
§9.1 apply as well.

**The row cap is data-dependent, so it truncates instead.** One `each`, and one
`data-table` or `list` that is not virtualised, draws at most **1 000** items. A longer
list is cut at 1 000, silently, at bind time: data can't make a valid skin fail to load.
Virtualised lists (§5.4) draw only what is in view and hold up to 100 000. `take` in an
expression is still capped at 1 000.

## 9. Loading and validation

1. **Read the package.** Admit each file by its path, type and size (§1, §8; S10, S11,
   S12), check each asset's content, and parse the KDL files as KDL v2. A folder is read
   with `SkinPackage::load`, the files of a zip with `SkinPackage::from_files`; both run
   the same checks.
2. **Walk the tree into our AST and validate it:**
   - element and property names;
   - styles and tokens;
   - contract names (sources, fields, actions, routes, sections, parts, variants) and the
     contract version (S16);
   - accessible names (S14);
   - app-widget contrast and sizes (S7);
   - limits (§8).
3. **Parse templates and expressions once, here, and keep them in the cached skin.**
   Binding a route on a data change only evaluates (design 24 §6).
4. **Bind a route** against live data and the skin's UI state to produce the IR (design 24
   §2). A route whose binding fails falls back (design 26 §8). The loader reports why, with
   file and line.

The loader is built in three PRs:
- **B3b** does steps 1 and 3 and the structural part of step 2: names, shapes, types,
  ranges, token references, limits and the accessible-name rule. Every template and
  expression is parsed there.
- **B3c** does the contract part of step 2. Every name resolves once to its `&'static`
  contract entry, kept in the tree so binding never looks a name up by string: an
  element's `Resolved` holds its actions with their arguments matched to the action's
  parameters, its app widget, part, variants and `tabs` sections, and a source name or
  call in an expression holds its `SourceSpec`. It checks the routes and sections of
  `nav.go` and `tabs`, parts, variant values and placements, the parts that can't be
  hidden (S5), `settings.set` keys (S21), §7's names, field paths and types, and
  component parameters at each `use`. S7 is not checked yet: its static checks land with
  #563.
- **B4a** adds the IR crate and **B4b** binding (§9.1 describes what it does, and
  design 24 §2 its API).

Every finding is a miette diagnostic with a stable code (`gogo_skin::<rule>`), the file,
line and span, and a help line:
- **skin errors** fail the skin, and the default skin is used (S12, S16): everything in
  `skin.kdl`, `tokens.kdl`, `styles.kdl`, a component or an asset, and every limit;
- **route errors** fail one route, which falls back: everything in `routes/<name>.kdl`;
- **warnings** don't fail anything: a status shown by colour alone (S18), a property set
  twice in a block, a `case` that can never match, and a route file the manifest doesn't
  list.

`gogo-gui --check-skin <dir>` prints them without opening a window.

### 9.1 What binding does

Binding evaluates; it parses nothing (§7). A bound route is an IR tree (design 24 §2) and
the tables behind its ids: each action of the tree with its arguments, and each app widget
with the skin's variants and part styles.

- **Provenance.** A traced bind (`bind_traced`, the dev mode's inspector, design 25 §8)
  also records, for each node an element made (a table's rows and cells included): the element, its file and line, whether the
  text is the default skin's, the repeats, components and cases around it, `style=`, each
  expression with what it gave, the skin's names in scope and the action with its
  arguments; and, on the parent, the children a `when`, an empty `each` or a `switch` left
  out. Values are short text for display: a list shows its length, a record its field
  names, a masked value its mask. The tree is the same as an ordinary bind's, and an
  ordinary bind records nothing.
- **Keys.** Each node has a stable path id: `root/row.0/button.2`, with the element's
  index among its siblings, `each.1#3` for the fourth item of a repeat, and `use.4` for a
  component. The same skin and the same data give the same keys, and a `when` that is
  false leaves the indices of its siblings as they are.
- **Style order.** A node gets, in this order: the base properties of its kind's style
  (`style "button"`) and of the styles of `style=`, left to right; then the states in
  effect, of the same styles in the same order; then, last, its own inline properties
  (§4). A state always beats a base, whichever style the base is in: with
  `style="first second"`, `first`'s `:on` beats `second`'s plain `fill`, as `:hover`
  does over a base in CSS. Once hover is drawn (the binder doesn't apply `:hover` yet),
  `:on` applies after `:hover` within one style, in whatever order they are written, so a
  latched control keeps its face under the pointer. A later style's `:hover` still beats
  an earlier one's `:on`. A node with a `tone` also gets the `<name>.<tone>` variant of
  each of those styles that exists (`chip.warn`, `mark.success`), after them all. `tone`
  colours nothing by itself.
- **Inheritance.** Text properties (§5.2) and `bloom-text` pass from an element to its
  children, starting from `font.body` and `text-hi`. Nothing else passes down, and box
  effects don't: they accumulate only through the style order above.
- **States.** `:on` is in effect for an element whose `on=` (a `button`, `menu`, `toggle`,
  `dot`, `led`), the current `tabs` section, or `highlight=` row says so, and `:focus` becomes the
  node's focus paint. `:hover`, `:pressed` and `:disabled` are read and checked at load,
  and have no place in the IR yet. The parts of the app's guarded widgets (§5.5) are
  computed without states, `:focus` apart, so their contrast checks see no skin
  `:hover`. Drawing hover must hold a part's hover paint to the same rules as its focus
  paint, or leave the part without it.
- **Element defaults,** before any style: `row`, `button`, `chip`, `badge`, `display`,
  `menu`, `select`, `field`, `tabs` and `tab` lay their children out in a row with centred
  items (`tabs` aligns to the end, `button` also centres its content); `column`, `box`,
  `form` and the rest are vertical. `spacer` has `grow 1` and `divider` a height of 1 that
  stretches. `dot` and `led` are 8 px circles that don't shrink, `toggle` is 34 × 18 with
  a 14 px circular knob, and an `icon` is 0.9 of its text size square.
- **Position.** Every node is in the flow (§4) unless it has `inset`, which makes it
  absolutely positioned against its parent; in a `layer` every child is in the one cell.
- **The page.** The root node fills the window and takes the style `page`, if the skin
  has one. The `shell` route draws the route named by the `route.current` source in its
  `outlet`; that route is read from the skin, or falls back, on its own.
- **Limits at bind.** A list of more than 1 000 items is cut at 1 000 in an `each` and a
  `data-table`, silently (§8). A route that binds to more than 100 000 nodes, takes more
  than 500 000 steps (§8), or nests deeper than 96 levels of components, repeats and
  outlets, fails to bind.
- **Input arguments.** An argument that reads `on` or `value` can't be known at bind, so
  it is kept with what its parameter requires, and checked when the value is computed
  (`PendingArg::eval`): a masked value (S1, S2), one of a fixed set of words, the type of
  a `ui` value, a route's section, a required parameter that comes out null. A value that
  fails makes the call fail with an error, and nothing runs. A parameter the skin must
  write out (a route, a `ui` variable, a settings key, a palette scope) can't read the
  input at all: `args="key={value}"` on `settings.set` is a load error.
- **Actions through components.** `action="{p}"` in a component is the action the `use`
  named, resolved once at load and kept with that `use`; bind never looks an action up by
  its name.
- **What still fails the route** is whatever the data can break after the loader's checks
  (§7, "Failures"), and: a control whose accessible name comes out empty (S14), a masked
  value as an action argument (S1, S2), a `settings.set` key off the skin-settable list
  (S21), a null for an action parameter that is required, a `progress` outside 0 to 1, a
  hidden part that can't be hidden (S5) and a borrowed fragment that does not hold for the
  skin (§5.7).
- **Fallback** (design 26 §8) is per route: a route the skin doesn't cover, or that failed
  to load or to bind, is the default skin's route, drawn with the active skin's tokens
  (a token only the default skin defines reads from the default skin) and the default
  skin's own `ui` state. The binder reports which routes fell back and why, with file and
  line.

## 10. Installing

- **Built-in skins** are embedded in the app and load through the same loader (S17). Each
  lives in `crates/gogo-skins/skins/<name>/`; `gogo_skins::builtin()` returns their files as
  `(path, bytes)` for `SkinPackage::from_files`. A built-in is only a skin: it gets no
  setting, action or screen another skin can't have (S21), and the safety screens stay the
  app's. The Default skin is the fallback for every route, and the skin the loader's and
  binder's tests use, so there is one copy of it.
- **The built-in skins** are:
  - `default`: dark, the calm everyday skin;
  - `instrument`: light, an instrument unit with modules, keys, lamps and backlit displays,
    using every effect of §6 but `blur-behind`;
  - `slab`: light, flat blocks with thick ink outlines and hard shadows and no other
    effect, key hints on its buttons and along the bottom for keys that work there.
- **What every built-in is held to:** no findings at all, every route of the contract
  covered, every action the Default skin offers on the same data, and text and focus
  colours that can be read.
- **Third-party skins** live in the skin folder (design 25 §9).
- **Installing** means importing a folder or a zip (`gogo_skin::import`):
  - the app reads it into memory under the limits and validates it with the loader;
  - it writes exactly those bytes into the skin folder, or nothing at all.
- There is no online gallery and no auto-update.

What an import takes and refuses:

- **The skin's name** is the one `skin.kdl` gives. The source folder or file can be
  called anything. `default`, `instrument` and `slab` are refused: they are the built-in
  skins' names.
- **A zip** holds the skin at its root, or inside one top folder, as most tools pack a
  folder.
- **Refused in a zip:** an entry whose path breaks §1's rules (nothing is normalised); a
  symlink or other special file; an encrypted entry, or one neither stored nor deflated;
  two entries with one name, or with names differing only in ASCII case; a name that is
  both a file and a folder; an entry whose packed bytes run past the archive or are also
  another entry's; and everything over a limit (§8). Unpacked sizes are counted as they
  come out, never taken from the archive, and the entry count is checked before the
  archive's index is read.
- **Messages** show names from a source with control, invisible and text-reordering
  characters replaced.
- **A folder** is walked as `SkinPackage::load` walks it, and can't be one inside the
  skin folder.
- **System files.** `__MACOSX` and `.DS_Store` are passed over and not installed.
  Anything else a skin can't hold (§1) refuses the import, a `README.md` or a `.git`
  included.
- **Errors refuse it,** route errors too. Warnings don't.
- **Any mode will do.** A skin may have `dark`, `light` or both: one without the mode asked
  for is drawn in the one it has (design 25 §9).
- **Nothing partial.** The files are written to a staging folder (`.import`) under a lock,
  loaded once more from there, and renamed into place. A refused or failed import leaves
  the skin folder as it was. Files are written as new, without execute bits, and nothing
  of a skin is run.
- **Replacing** an installed name has to be asked for. The old skin is kept as
  `.old-<name>` until the new one is in place, and an import cut off between the two is
  put right by the next one.
- **Dev mode** (design 25 §8) watches a folder and re-loads it on every save.
