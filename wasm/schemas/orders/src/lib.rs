//! The orders example's schema: it names what entries refer to by id, however deep in their
//! values, by its name and that of what it refers to in turn.

use almanac_common::{key::KeyPart, key_path};
use almanac_wasm_shared::{
    schema::{EntrySchema, KeySchema, KindSchema, LabelRequest, PathSchema, Schema},
    schema_app, state_get,
};

struct OrdersSchema;

schema_app!(OrdersSchema);

fn named(kind: &str) -> KindSchema {
    KindSchema::new(kind)
        .key(KeySchema::new("id").required())
        .key(KeySchema::new("name").required())
}

fn get(kind: &str, id: &str, key: &str) -> Option<String> {
    state_get(key_path!(kind, id, key)).ok()
}

fn called(kind: &str, id: &str) -> Option<String> {
    let name = get(kind, id, "name")?;
    Some(match kind {
        "supplier" => format!(
            "{name}, from {}",
            called("country", &get(kind, id, "country")?)?
        ),
        "product" => format!(
            "{name} ({})",
            called("supplier", &get(kind, id, "supplier")?)?
        ),
        _ => name,
    })
}

impl Schema for OrdersSchema {
    fn schema() -> EntrySchema {
        EntrySchema {
            kinds: vec![
                named("country"),
                named("supplier").key(KeySchema::new("country").required().reference()),
                named("product").key(KeySchema::new("supplier").required().reference()),
                KindSchema::new("order")
                    .key(KeySchema::new("first").reference())
                    .key(
                        KeySchema::new("shipments")
                            .required()
                            .inside(PathSchema::new("*.to.country").reference())
                            .inside(PathSchema::new("*.lines.*.product").reference()),
                    ),
            ],
            state: Vec::new(),
        }
    }

    fn label(request: &LabelRequest) -> Option<String> {
        let kind = match request.key.as_str() {
            "shipments" if request.is_at("*.to.country") => "country",
            "shipments" | "first" => "product",
            key => key,
        };
        called(kind, request.value.as_str()?)
    }
}
