//! The shop example's schema, for apps that edit entries themselves: items by name and price,
//! and sales of items by their id, which the suggestions and labels name, in entries and in the
//! state.

use rigatonn_common::{key::KeyPart, key_path, value};
use rigatonn_wasm_shared::{
    StateError,
    schema::{
        EntrySchema, KeySchema, KindSchema, LabelRequest, PathSchema, Schema, StateLabelRequest,
        SuggestRequest, Suggestion, Value,
    },
    schema_app, state_get,
};

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
struct Item {
    name: String,
    price: u32,
}

/// Reads a value that's missing until something is first written there.
fn get_or_default<T: serde::de::DeserializeOwned + Default>(
    path: &[KeyPart],
) -> Result<T, StateError> {
    match state_get::<T>(path) {
        Ok(v) => Ok(v),
        Err(StateError::StateDeserialize(value::Error::EndOfRows)) => Ok(T::default()),
        Err(err) => Err(err),
    }
}

fn money(cents: u64) -> String {
    format!("${}.{:02}", cents / 100, cents % 100)
}

fn items() -> Vec<Item> {
    get_or_default(key_path!("items")).unwrap_or_default()
}

struct ShopSchema;

schema_app!(ShopSchema);

impl Schema for ShopSchema {
    fn schema() -> EntrySchema {
        EntrySchema {
            kinds: vec![
                KindSchema::new("item")
                    .key(KeySchema::new("name").required())
                    .key(KeySchema::new("price").required()),
                KindSchema::new("sale")
                    .key(KeySchema::new("item").required().reference())
                    .key(KeySchema::new("actual_paid").required()),
            ],
            state: vec![
                PathSchema::new("sales.*.date").datetime(),
                PathSchema::new("sales.*.entries.*.item_ref").reference(),
            ],
        }
    }

    fn suggest(request: &SuggestRequest) -> Vec<Suggestion> {
        let items = items();
        match (request.kind.as_str(), request.key.as_str()) {
            ("sale", "item") => {
                let prefix = request.prefix.to_lowercase();
                items
                    .iter()
                    .enumerate()
                    .filter(|(_, item)| item.name.to_lowercase().contains(&prefix))
                    .map(|(id, item)| {
                        let sold = Value::Map(vec![
                            ("id".into(), (id as u64).into()),
                            ("quantity".into(), 1.into()),
                        ]);
                        Suggestion::new(sold).label(format!(
                            "{} {}",
                            item.name,
                            money(item.price as u64)
                        ))
                    })
                    .collect()
            }
            // what the items so far add up to
            ("sale", "actual_paid") => {
                let total: u64 = request
                    .values
                    .iter()
                    .filter(|(key, _)| key == "item")
                    .filter_map(|(_, item)| {
                        let price = items.get(item["id"].as_u64()? as usize)?.price as u64;
                        Some(price * item["quantity"].as_u64().unwrap_or(1))
                    })
                    .sum();
                vec![Suggestion::new(total).label(format!("the total, {}", money(total)))]
            }
            _ => Vec::new(),
        }
    }

    /// A sale's items by their name.
    fn label(request: &LabelRequest) -> Option<String> {
        match (request.kind.as_str(), request.key.as_str()) {
            ("sale", "item") => {
                let id = request.value["id"].as_u64()? as usize;
                items().get(id).map(|item| item.name.clone())
            }
            _ => None,
        }
    }

    /// The items sold by their name.
    fn state_label(request: &StateLabelRequest) -> Option<String> {
        match request.parts().as_slice() {
            ["sales", _, "entries", _, "item_ref"] => {
                let id = request.value.as_u64()? as usize;
                items().get(id).map(|item| item.name.clone())
            }
            _ => None,
        }
    }
}
