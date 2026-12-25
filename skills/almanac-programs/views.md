# Views (`view_<name>.rs`)

What the members' apps show of the state, and the entries they ask for. A view is a
[hypereffect](https://andunieee.github.io/hypereffect/) server: it sends elements and signals,
and hears actions. The apps draw it, on phones and desktops. All it takes to write one is on
this page: nothing else is exported, so don't look for more by compiling guesses.

[example_view.rs](example_view.rs) is a whole view, of a shop: read it before you write your
first. It shows lists of rows with buttons, forms, reading the state, and dates.

```rust
use almanac_common::{key::KeyPart, key_path};
use almanac_wasm_shared::{
    state_get,
    view::{Action, EntryOutcome, EntryRequest, EntryResult, EntryValues, Handler, Map, Outbox, View,
         Value, add_entry, button, card, cel, column, input, json, list, row, select, text},
    view_app,
};

#[derive(Default)]
struct LedgerView;

view_app!(LedgerView);

impl View for LedgerView {
    /// a renderer connected: send the signals and every element
    fn hello(&mut self, out: &mut Outbox, signals: &Map<String, Value>) {}
    /// the user did something with an action handler; its signals are user input
    fn action(&mut self, out: &mut Outbox, action: &Action) {}
    /// the state may have changed: send the signals (or elements) that show it
    fn state_changed(&mut self, out: &mut Outbox) {}
    /// what became of an entry asked for with `add_entry`
    fn entry(&mut self, out: &mut Outbox, result: &EntryResult) {}
}
```

A view is made (with `Default`) for each session, and kept between calls: it can keep what the user
is doing (a tab, a cart) in its fields.

A view only has the **state**, read with `state_get`:

- **there's no clock**: nothing says what time it is now. Show dates as they are ("due 2026-12-30"),
  sorted, instead of what's late or due today. An entry added without `when` happens now, and the
  state module, which sees its `when()`, can keep it;
- **it can't list entries**: what it shows of them, `state.rs` has to keep in the state;
- a path nothing was written to fails to read: `state_get::<T>(path).ok()`, or
  `.unwrap_or_default()`. A map is read whole into a `BTreeMap<String, T>`.

## Elements

`out.element(button("save").parent("main").label("Save").on_press(Handler::action("save")))`.
Each has an id, unique in the view, and a parent (none for the root: send one `column("main")`
first). Sending an element with an id already sent replaces it; `out.remove(id)` removes it.
The constructors are `column`, `row`, `card`, `list`, `tabs`, `tab`, `dialog`, `text`, `notice`,
`badge`, `image`, `divider`, `progress`, `button`, `input`, `checkbox`, `select`, `slider` and
`file`. Their attributes, set with methods of the same name: `text`, `label`, `title`,
`variant` (`text`: `h1`, `h2`, `body`, `caption`; `button`: `primary`, `plain`; `input`:
`number`, `multiline`, `password`, `email`; `notice`: `info`, `success`, `warning`, `failure`),
`placeholder`, `options` (for `select`: `json!([{"value": "a", "label": "A"}])`), `visible`,
`disabled`, `error`, `empty` (what an empty `list` says), `wrap` (rows), `open` (dialogs),
`min`, `max`, `step`. Controls (`input`, `checkbox`, `select`, `slider`, `tabs`) read and write
the signal at `.bind("path")`.

All they take, besides `visible` (and `disabled`, for controls); the first of the variants is the
default unless another is marked `*`:

| element | attributes |
| --- | --- |
| `column` | `gap` (`none`, `small`, `medium`*, `large`), `align` (`start`, `center`, `end`, `stretch`*) |
| `row` | `gap`, `align`, `justify` (`start`, `center`, `end`, `between`), `wrap` (bool) |
| `card` | `title`, `gap` |
| `list` | `empty`; its children are its rows, any elements |
| `tabs` | `bind` (the id of the tab shown), `on_change`; its children are only `tab`s |
| `tab` | `label`, `gap`; only inside `tabs` |
| `dialog` | `open` (bool), `title`, `on_dismiss`; only at the root, with no parent |
| `text` | `text`, `variant` (`h1`, `h2`, `h3`, `body`*, `caption`, `code`) |
| `notice` | `title`, `text`, `variant` (`info`, `success`, `warning`, `failure`) |
| `badge` | `text`, `variant` (`neutral`, `info`, `success`, `warning`, `failure`) |
| `image` | `src`, `alt`, `variant` (`inline`, `thumbnail`, `avatar`, `full`) |
| `progress` | `value` (0 to 1), `label`, `variant` (`bar`, `spinner`) |
| `button` | `label`, `variant` (`secondary`*, `primary`, `plain`, `success`, `failure`), `on_press` |
| `input` | `bind`, `label`, `placeholder`, `error`, `variant` (`text`, `multiline`, `password`, `number`, `email`), `on_change`, `on_submit` |
| `checkbox` | `bind`, `label`, `variant` (`checkbox`, `switch`), `on_change` |
| `select` | `bind`, `label`, `options`, `variant` (`dropdown`, `radio`, `segmented`), `on_change` |
| `slider` | `bind`, `label`, `min`, `max`, `step`, `on_change` |

There are no tables: a list with a `row` for each thing does it. Rows get narrow on a phone: put
long text in a `column`. Elements show after those sent before them in the same parent, unless
`.before("id")` says where. For rows that come and go, keep the ids you sent in the view's fields,
and `out.remove` those that are gone. A row sent again keeps its place: when their order changes,
remove them and send them again in the new one.

## Signals

`out.signal(json!({"count": 3, "form": {"amount": ""}}))` merges into the signals the renderer
has (`null` removes one). Any attribute may be an expression of them instead of a value:
`cel("'Count: ' + string(s.count)")`, `cel("has(s.form.amount) ? '' : 'Say how much'")` (CEL:
`s` is the signals; `has()` checks a field is there, as a cleared or unparsable number input is
removed). Show the state through signals, and send them again in `state_changed`: the elements
stay, and the expressions follow.

## Handlers

`Handler::action("save")` sends an `Action` to `action`, with every signal in `action.signals`
(`action.signal("form.amount") -> Option<&Value>`), and `.payload(json)` if given
(`action.payload_as::<T>()`), which tells apart the buttons of a list's rows.
`Handler::patch(json!({...}))` changes signals in the renderer itself, with no action (to clear
a field, open a dialog): `.with_patch` does both.

## Entries

`add_entry(&EntryRequest::new("expense", EntryValues::new().with("amount", 1250)))` asks for
one, added once the handler returns, if the state module takes it. Set `.when = Some(unix
seconds)` for something that didn't happen now. What became of it comes to `entry`:
`EntryOutcome::Id(_)` once added (clear the form, say so), `EntryOutcome::Error(why)` when the
state module skipped it (show `why`).

## Looks

Keep views simple and clear on a phone: a title, what matters most first, cards for groups, short
labels.

## Trying one

Try every view you write or change with `try_view`: look at what it shows (`printTree()`), use
its controls (`press`, `input`), and check the entries it adds and what the state becomes
(`entries()`, `state()`), and fix what's wrong.
