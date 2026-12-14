#[macro_use]
pub mod key;
pub mod ai;
pub mod entry;
pub mod report;
pub mod rmp_json;
pub mod schema;
pub mod state;
pub mod value;
pub mod view;

pub const ROW_COUNT_BYTES: usize = 4;
pub const KEY_LEN_BYTES: usize = 2;
pub const VAL_LEN_BYTES: usize = 4;

/// The name a peer goes by when it isn't given one: the host it runs on and the app it runs, so
/// that the apps on one machine don't go by the same name ("bob (admin)", "bob (app)").
pub fn default_name(host: &str, app: &str) -> String {
    let host = host.trim();
    if host.is_empty() {
        app.to_string()
    } else {
        format!("{host} ({app})")
    }
}

#[derive(Debug, num_enum::IntoPrimitive, num_enum::FromPrimitive)]
#[repr(i32)]
pub enum Opcode {
    Set = 1,
    Delete = 2,
    Push = 3,
    Pop = 4,
    Remove = 5,
    SwapRemove = 6,
    Incr = 7,
    Decr = 8,

    #[num_enum(default)]
    Unknown,
}
