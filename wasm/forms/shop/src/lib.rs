//! The shop example's forms, for apps that edit entries themselves: items by name and price,
//! and sales of items by their id, which the suggestions name.

use rigatonn_common::{key::KeyPart, key_path, value};
use rigatonn_wasm_shared::{
    StateError,
    form::{Form, FormSchema, KeyForm, KindForm, SuggestRequest, Suggestion},
    form_app,
    logger::Logger,
    state_get,
};
use serde_json::json;

static LOGGER: Logger = Logger;

#[unsafe(no_mangle)]
pub extern "C" fn init() {
    log::set_logger(&LOGGER).unwrap();
    log::set_max_level(log::LevelFilter::Debug);
}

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

struct ShopForm;

form_app!(ShopForm);

impl Form for ShopForm {
    fn schema() -> FormSchema {
        FormSchema {
            kinds: vec![
                KindForm::new("item")
                    .key(KeyForm::new("name").required())
                    .key(KeyForm::new("price").required()),
                KindForm::new("sale")
                    .key(KeyForm::new("item").required())
                    .key(KeyForm::new("actual_paid").required()),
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
                        Suggestion::new(json!({ "id": id, "quantity": 1 })).label(format!(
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
                    .0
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
}
