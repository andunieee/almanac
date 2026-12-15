//! JavaScript scripts that use a view of a [`Simulation`] as a person would, and check what it
//! shows and what came of it, after hypb's (`hypb run`). They run on the boa engine, on the
//! thread that calls [`run`], until they're done: every helper does what it does at once
//! (a press runs the view's handler, adds the entries it asks for and updates what it shows),
//! so there's nothing to wait for.
//!
//! ```js
//! printTree();
//! input("amount", 1250);
//! press("add");
//! assert(state("total") == 1250, "the total counts it");
//! const row = queryOne({ type: "text", text: "Lunch" });
//! print(row ? "listed" : "not listed");
//! ```
//!
//! What it prints comes back, with what happened along the way (entries added or skipped, what
//! the view and the renderer complained about) as `·` lines where it happened.

use crate::simulation::{Simulation, TryEntry, ViewSim, compact};
use boa_engine::object::ObjectInitializer;
use boa_engine::{
    Context, JsArgs, JsError, JsResult, JsValue, NativeFunction, Source, js_error, js_string,
};
use rigatonn_common::view::EntryOutcome;
use serde_json::Value;
use std::cell::RefCell;

/// The most a script prints, in characters: what's past it is cut.
pub const MAX_OUTPUT: usize = 20_000;
/// The most iterations of one loop in a script.
const MAX_LOOP: u64 = 1_000_000;
const MAX_RECURSION: usize = 512;

/// What the helpers act on.
struct Host {
    simulation: Simulation,
    view: ViewSim,
    out: String,
}

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Host) -> R) -> R {
    HOST.with_borrow_mut(|h| f(h.as_mut().expect("a script is running")))
}

/// What came of a script.
pub struct Ran {
    pub simulation: Simulation,
    pub view: ViewSim,
    /// what it printed, with what happened along the way
    pub output: String,
    /// why it stopped before its end: an exception, or a helper that failed
    pub error: Option<String>,
}

impl Ran {
    /// What it printed and, if it failed, why: for a person or a model to read.
    pub fn report(&self) -> String {
        let mut report = self.output.clone();
        if let Some(error) = &self.error {
            report.push_str(&format!("The script stopped: {error}\n"));
        }
        if report.is_empty() {
            report = "The script printed nothing.\n".into();
        }
        report
    }
}

/// Runs `script` against `view`, a view of `simulation`, and hands both back with what came
/// of it. Blocks until the script is done.
pub fn run(simulation: Simulation, mut view: ViewSim, script: &str) -> Ran {
    let mut out = String::new();
    // what happened when the view opened
    for note in view.take_notes() {
        out.push_str(&format!("· {note}\n"));
    }
    HOST.set(Some(Host {
        simulation,
        view,
        out,
    }));
    let mut ctx = Context::default();
    ctx.runtime_limits_mut().set_loop_iteration_limit(MAX_LOOP);
    ctx.runtime_limits_mut().set_recursion_limit(MAX_RECURSION);
    let result = install(&mut ctx).and_then(|()| {
        ctx.eval(Source::from_bytes(script))?;
        ctx.run_jobs()
    });
    let error = result.err().map(|e| describe(e, &mut ctx));
    notes();
    let host = HOST.take().expect("a script was running");
    let mut output = host.out;
    if output.len() > MAX_OUTPUT {
        let mut end = MAX_OUTPUT;
        while !output.is_char_boundary(end) {
            end -= 1;
        }
        output.truncate(end);
        output.push_str("\n… (cut)\n");
    }
    Ran {
        simulation: host.simulation,
        view: host.view,
        output,
        error,
    }
}

fn describe(e: JsError, ctx: &mut Context) -> String {
    match e.into_opaque(ctx) {
        Ok(v) => v
            .to_string(ctx)
            .map_or_else(|_| v.display().to_string(), |s| s.to_std_string_escaped()),
        Err(e) => e.to_string(),
    }
}

/// Moves what happened in the view to the output.
fn notes() {
    with(|h| {
        for note in h.view.take_notes() {
            h.out.push_str(&format!("· {note}\n"));
        }
    });
}

type Native = fn(&JsValue, &[JsValue], &mut Context) -> JsResult<JsValue>;

fn install(ctx: &mut Context) -> JsResult<()> {
    let globals: &[(&str, usize, Native)] = &[
        ("signals", 0, signals),
        ("signal", 1, signal),
        ("tree", 0, tree),
        ("element", 1, element),
        ("query", 1, query),
        ("queryOne", 1, query_one),
        ("press", 1, press),
        ("input", 2, input),
        ("trigger", 2, trigger),
        ("write", 2, write),
        ("action", 3, action),
        ("state", 1, state),
        ("entries", 0, entries),
        ("addEntry", 3, add_entry),
        ("assert", 2, assert),
        ("print", 0, print),
        ("printTree", 0, print_tree),
    ];
    for (name, len, f) in globals {
        ctx.register_global_callable(js_string!(*name), *len, NativeFunction::from_fn_ptr(*f))?;
    }
    let console = ObjectInitializer::new(ctx)
        .function(NativeFunction::from_fn_ptr(print), js_string!("log"), 0)
        .function(NativeFunction::from_fn_ptr(print), js_string!("info"), 0)
        .function(NativeFunction::from_fn_ptr(print), js_string!("error"), 0)
        .function(NativeFunction::from_fn_ptr(print), js_string!("warn"), 0)
        .build();
    let attr = boa_engine::property::Attribute::all();
    ctx.register_global_property(js_string!("console"), console, attr)?;
    Ok(())
}

// conversions

fn to_js(v: &Value, ctx: &mut Context) -> JsResult<JsValue> {
    JsValue::from_json(v, ctx)
}

/// A JS value as JSON: `undefined` is `None`, and whole floats are integers, so that `2.0`
/// reaches the view as `2`.
fn from_js(v: &JsValue, ctx: &mut Context) -> JsResult<Option<Value>> {
    Ok(v.to_json(ctx)?.map(integral))
}

fn integral(v: Value) -> Value {
    match v {
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() < 2f64.powi(53) => {
                (f as i64).into()
            }
            _ => Value::Number(n),
        },
        Value::Array(a) => Value::Array(a.into_iter().map(integral).collect()),
        Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (k, integral(v))).collect()),
        v => v,
    }
}

fn string_arg(args: &[JsValue], i: usize, what: &str, ctx: &mut Context) -> JsResult<String> {
    let v = args.get_or_undefined(i);
    if v.is_undefined() {
        return Err(js_error!(TypeError: "missing {}", what));
    }
    Ok(v.to_string(ctx)?.to_std_string_escaped())
}

/// A helper's failure, as an exception the script can catch.
fn failed(why: String) -> JsError {
    js_error!(Error: "{}", why)
}

/// Deep equality, with numbers compared by value (`1` equals `1.0`).
fn json_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(a, b)| json_eq(a, b))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|w| json_eq(v, w)))
        }
        (a, b) => a == b,
    }
}

// elements

/// Whether an element has everything in `filter`: `id`, `type`, `parent` and `value` are
/// compared with the element's, `action` with the actions of its handlers, and any other key
/// with the attribute of that name.
fn matches(el: &Value, filter: &serde_json::Map<String, Value>) -> bool {
    filter.iter().all(|(k, want)| match k.as_str() {
        "id" | "type" | "parent" | "value" => json_eq(&el[k], want),
        "action" => el["handlers"]
            .as_array()
            .is_some_and(|hs| hs.iter().any(|h| json_eq(&h["action"], want))),
        _ => json_eq(&el["attrs"][k], want),
    })
}

/// Whether `el` passes `filter`: a function called with it, or an object as in [`matches`].
fn passes(el: &Value, filter: &JsValue, ctx: &mut Context) -> JsResult<bool> {
    if let Some(f) = filter.as_callable() {
        let arg = to_js(el, ctx)?;
        return Ok(f.call(&JsValue::undefined(), &[arg], ctx)?.to_boolean());
    }
    match from_js(filter, ctx)? {
        Some(Value::Object(f)) => Ok(matches(el, &f)),
        None => Ok(true),
        Some(_) => Err(js_error!(TypeError: "a filter is a function or an object")),
    }
}

fn select(filter: &JsValue, ctx: &mut Context) -> JsResult<Vec<Value>> {
    let all = with(|h| h.view.elements());
    let mut out = Vec::new();
    for el in all {
        if passes(&el, filter, ctx)? {
            out.push(el);
        }
    }
    Ok(out)
}

// the helpers

/// `signals()`: the signals the renderer has.
fn signals(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let v = with(|h| h.view.client.signals().clone());
    to_js(&v, ctx)
}

/// `signal(path)`: the value at a signal path such as `form.amount`, or `undefined`.
fn signal(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let path = string_arg(args, 0, "signal path", ctx)?;
    match with(|h| h.view.client.value(&path).cloned()) {
        Some(v) => to_js(&v, ctx),
        None => Ok(JsValue::undefined()),
    }
}

/// `tree()`: everything shown, as nested elements with their resolved attributes.
fn tree(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let v = with(|h| serde_json::to_value(h.view.client.tree()).unwrap_or_default());
    to_js(&v, ctx)
}

/// `element(id)`: the element (`{id, type, parent, children, attrs, value, handlers}`), or
/// `null`.
fn element(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let id = string_arg(args, 0, "element id", ctx)?;
    match with(|h| h.view.element(&id)) {
        Some(v) => to_js(&v, ctx),
        None => Ok(JsValue::null()),
    }
}

/// `query(filter)`: the elements that pass a filter: a function, or an object such as
/// `{type: "button", action: "add"}`.
fn query(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let found = select(args.get_or_undefined(0), ctx)?;
    to_js(&Value::Array(found), ctx)
}

/// `queryOne(filter)`: the first element that passes a filter, or `null`.
fn query_one(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    match select(args.get_or_undefined(0), ctx)?.into_iter().next() {
        Some(v) => to_js(&v, ctx),
        None => Ok(JsValue::null()),
    }
}

/// Runs the handler in attribute `event` of element `id`. Returns whether it sent an action.
fn fire(id: &str, event: &str) -> JsResult<JsValue> {
    let fired = with(|h| h.view.trigger(&mut h.simulation, id, event));
    notes();
    fired.map(JsValue::from).map_err(failed)
}

/// `trigger(id, event)`: runs one of the element's handlers, such as `onSubmit`. Returns
/// whether it sent an action.
fn trigger(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let id = string_arg(args, 0, "element id", ctx)?;
    let event = string_arg(args, 1, "event", ctx)?;
    fire(&id, &event)
}

/// `press(id)`: presses a button.
fn press(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let id = string_arg(args, 0, "element id", ctx)?;
    fire(&id, "onPress")
}

/// `input(id, value)`: edits a control as the user would: writes its bound signal and runs its
/// `onChange`. Returns whether that sent an action.
fn input(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let id = string_arg(args, 0, "element id", ctx)?;
    let value = from_js(args.get_or_undefined(1), ctx)?.unwrap_or(Value::Null);
    let fired = with(|h| h.view.input(&mut h.simulation, &id, value));
    notes();
    fired.map(JsValue::from).map_err(failed)
}

/// `write(path, value)`: writes a signal, as a bound control does. Nothing is sent: the view
/// sees it with the next action.
fn write(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let path = string_arg(args, 0, "signal path", ctx)?;
    let value = from_js(args.get_or_undefined(1), ctx)?.unwrap_or(Value::Null);
    with(|h| h.view.client.write(&path, value));
    Ok(JsValue::undefined())
}

/// `action(name, payload?, signals?)`: sends an action, with the current signals and
/// `signals` merged into them.
fn action(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let name = string_arg(args, 0, "action name", ctx)?;
    let payload = from_js(args.get_or_undefined(1), ctx)?;
    let patch = match from_js(args.get_or_undefined(2), ctx)? {
        None | Some(Value::Null) => None,
        Some(p @ Value::Object(_)) => Some(p),
        Some(_) => return Err(js_error!(TypeError: "signals must be an object")),
    };
    let sent = with(|h| {
        h.out.push_str(&format!("· sends the action {name}\n"));
        h.view
            .action(&mut h.simulation, &name, payload, patch.as_ref())
    });
    notes();
    sent.map(|()| JsValue::undefined()).map_err(failed)
}

/// `state(path?)`: the simulated ledger's state at a dotted path, or all of it.
fn state(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let path = match args.get_or_undefined(0) {
        v if v.is_null_or_undefined() => String::new(),
        v => v.to_string(ctx)?.to_std_string_escaped(),
    };
    let v = with(|h| h.simulation.state(&path)).map_err(failed)?;
    to_js(&v, ctx)
}

/// `entries(limit?)`: the simulated ledger's newest live entries (20 unless `limit` says),
/// oldest first: `{kind, values, when}`.
fn entries(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let limit = match args.get_or_undefined(0) {
        v if v.is_null_or_undefined() => 20,
        v => v.to_number(ctx)?.max(0.0) as usize,
    };
    let v = with(|h| h.simulation.entries(Some(limit))).map_err(failed)?;
    to_js(&serde_json::to_value(v).unwrap_or_default(), ctx)
}

/// `addEntry(kind, values?, when?)`: adds an entry as an app would, outside the view, which is
/// then told the state changed. Returns `{added: true}` or `{skipped: why}`.
fn add_entry(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let kind = string_arg(args, 0, "entry kind", ctx)?;
    let values = match from_js(args.get_or_undefined(1), ctx)? {
        None | Some(Value::Null) => serde_json::Map::new(),
        Some(Value::Object(values)) => values,
        Some(_) => return Err(js_error!(TypeError: "an entry's values are an object")),
    };
    let when = match args.get_or_undefined(2) {
        v if v.is_null_or_undefined() => None,
        v => Some(v.to_number(ctx)?.max(0.0) as u64),
    };
    let entry = TryEntry { kind, values, when };
    let outcome = with(|h| {
        let outcome = h.simulation.add_entry(&entry)?;
        h.view.refresh(&mut h.simulation)?;
        Ok::<_, String>(outcome)
    });
    notes();
    let answer = match outcome.map_err(failed)? {
        EntryOutcome::Id(_) => serde_json::json!({ "added": true }),
        EntryOutcome::Error(why) => serde_json::json!({ "skipped": why }),
    };
    to_js(&answer, ctx)
}

/// `assert(condition, message?)`: stops the script, saying `message`, unless `condition`.
fn assert(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    if args.get_or_undefined(0).to_boolean() {
        return Ok(JsValue::undefined());
    }
    let message = match args.get_or_undefined(1) {
        v if v.is_undefined() => "an assertion failed".to_string(),
        v => v.to_string(ctx)?.to_std_string_escaped(),
    };
    Err(js_error!(Error: "{}", message))
}

/// The arguments joined by spaces: strings as they are, anything else as JSON.
fn line(args: &[JsValue], ctx: &mut Context) -> JsResult<String> {
    let mut out = Vec::with_capacity(args.len());
    for a in args {
        if let Some(s) = a.as_string() {
            out.push(s.to_std_string_escaped());
        } else if a.is_callable() || a.is_undefined() {
            out.push(a.display().to_string());
        } else {
            out.push(from_js(a, ctx)?.map_or_else(String::new, |v| compact(&v)));
        }
    }
    Ok(out.join(" "))
}

/// `print(...)`, `console.log(...)`.
fn print(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let line = line(args, ctx)?;
    with(|h| {
        h.out.push_str(&line);
        h.out.push('\n');
    });
    Ok(JsValue::undefined())
}

/// `printTree()`: prints the signals and what's shown, one line per element.
fn print_tree(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    with(|h| {
        let depicted = h.view.depict();
        h.out.push_str(&depicted);
    });
    Ok(JsValue::undefined())
}
