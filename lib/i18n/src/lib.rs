//! What the apps say, in every language they speak: the messages of `messages/<language>`, in
//! [Fluent](https://projectfluent.org), said with [`t!`]. The language is the device's, unless
//! the user picked one; it's the whole process's, and English until it's set.
//!
//! [`t!`] checks messages and their arguments against the English ones as it compiles, which
//! needs an `i18n.toml` in the crate that uses it. A message a language lacks is said in English.

use std::{
    collections::HashMap,
    sync::{
        LazyLock,
        atomic::{AtomicU8, Ordering},
    },
};

use fluent_bundle::{FluentResource, FluentValue, concurrent::FluentBundle};
use unic_langid::LanguageIdentifier;

#[doc(hidden)]
pub use i18n_embed_fl::fl;

/// A message in the language in use: `t!("page", number = 3)`.
#[macro_export]
macro_rules! t {
    ($($message:tt)*) => {
        $crate::fl!($crate::Messages, $($message)*)
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Language {
    English,
    Spanish,
    Portuguese,
    Indonesian,
}

impl Language {
    pub const ALL: [Language; 4] = [
        Language::English,
        Language::Spanish,
        Language::Portuguese,
        Language::Indonesian,
    ];

    pub fn tag(self) -> &'static str {
        match self {
            Language::English => "en",
            Language::Spanish => "es",
            Language::Portuguese => "pt-BR",
            Language::Indonesian => "id",
        }
    }

    /// What it's called in itself.
    pub fn name(self) -> &'static str {
        match self {
            Language::English => "English",
            Language::Spanish => "Español",
            Language::Portuguese => "Português (Brasil)",
            Language::Indonesian => "Bahasa Indonesia",
        }
    }

    /// The language of a locale like `es-MX` or `pt_BR.UTF-8`, whatever its region.
    pub fn of(locale: &str) -> Option<Language> {
        let language = locale.split(['-', '_', '.', '@']).next()?;
        match language.to_ascii_lowercase().as_str() {
            "en" => Some(Language::English),
            "es" => Some(Language::Spanish),
            "pt" => Some(Language::Portuguese),
            // "in" is what Java called it
            "id" | "in" => Some(Language::Indonesian),
            _ => None,
        }
    }

    /// The first of `locales` the apps speak, or else English.
    pub fn first_of(locales: impl IntoIterator<Item = impl AsRef<str>>) -> Language {
        (locales.into_iter())
            .find_map(|locale| Language::of(locale.as_ref()))
            .unwrap_or(Language::English)
    }

    fn messages(self) -> &'static str {
        match self {
            Language::English => include_str!("../messages/en/almanac.ftl"),
            Language::Spanish => include_str!("../messages/es/almanac.ftl"),
            Language::Portuguese => include_str!("../messages/pt-BR/almanac.ftl"),
            Language::Indonesian => include_str!("../messages/id/almanac.ftl"),
        }
    }
}

const NONE: u8 = u8::MAX;
static DEVICE: AtomicU8 = AtomicU8::new(Language::English as u8);
static PICKED: AtomicU8 = AtomicU8::new(NONE);

pub fn set_device(language: Language) {
    DEVICE.store(language as u8, Ordering::Relaxed);
}

/// Uses `language`, or the device's again.
pub fn pick(language: Option<Language>) {
    PICKED.store(language.map_or(NONE, |l| l as u8), Ordering::Relaxed);
}

pub fn picked() -> Option<Language> {
    Language::ALL
        .get(PICKED.load(Ordering::Relaxed) as usize)
        .copied()
}

pub fn current() -> Language {
    picked().unwrap_or_else(|| Language::ALL[DEVICE.load(Ordering::Relaxed) as usize])
}

type Bundle = FluentBundle<FluentResource>;

static BUNDLES: LazyLock<[Bundle; 4]> = LazyLock::new(|| Language::ALL.map(bundle));

fn bundle(language: Language) -> Bundle {
    let id: LanguageIdentifier = language.tag().parse().expect("a language's tag");
    let resource = FluentResource::try_new(language.messages().to_string())
        .unwrap_or_else(|(_, errors)| panic!("{} messages: {errors:?}", language.tag()));
    let mut bundle = FluentBundle::new_concurrent(vec![id]);
    bundle.set_use_isolating(false);
    bundle
        .add_resource(resource)
        .unwrap_or_else(|errors| panic!("{} messages: {errors:?}", language.tag()));
    bundle
}

/// What [`t!`] asks for messages.
#[doc(hidden)]
pub struct Messages;

impl Messages {
    pub fn get(&self, id: &str) -> String {
        self.get_args_concrete(id, HashMap::new())
    }

    pub fn get_args_concrete<'a>(&self, id: &str, args: HashMap<&'a str, FluentValue<'a>>) -> String {
        let args = args.into_iter().collect();
        [current(), Language::English]
            .into_iter()
            .find_map(|language| {
                let bundle = &BUNDLES[language as usize];
                let pattern = bundle.get_message(id)?.value()?;
                let said = bundle.format_pattern(pattern, Some(&args), &mut Vec::new());
                Some(said.into_owned())
            })
            .unwrap_or_else(|| id.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fluent_bundle::FluentArgs;
    use std::collections::{BTreeMap, BTreeSet};

    /// Each message's id, and the variables it uses.
    fn messages(language: Language) -> BTreeMap<String, BTreeSet<String>> {
        let mut found = BTreeMap::new();
        let mut last = String::new();
        for line in language.messages().lines() {
            if line.starts_with(|c: char| c.is_ascii_lowercase()) {
                last = line.split(' ').next().unwrap().to_string();
                assert!(
                    found.insert(last.clone(), BTreeSet::new()).is_none(),
                    "{last} is there twice"
                );
            }
            for part in line.split('$').skip(1).filter(|_| !line.starts_with('#')) {
                let name = part.split(|c: char| !c.is_alphanumeric()).next().unwrap();
                found.get_mut(&last).unwrap().insert(name.to_string());
            }
        }
        found
    }

    #[test]
    fn languages_say_the_same_messages() {
        let english = messages(Language::English);
        for language in Language::ALL {
            assert_eq!(messages(language), english, "{}", language.tag());
        }
    }

    #[test]
    fn every_message_formats() {
        for language in Language::ALL {
            let bundle = bundle(language);
            for (id, names) in messages(language) {
                for n in [0, 1, 2, 5, 1_000_000] {
                    let args: FluentArgs = names.iter().map(|name| (name.as_str(), n)).collect();
                    let mut errors = Vec::new();
                    let pattern = bundle.get_message(&id).unwrap().value().unwrap();
                    bundle.format_pattern(pattern, Some(&args), &mut errors);
                    assert!(errors.is_empty(), "{} {id}: {errors:?}", language.tag());
                }
            }
        }
    }

    #[test]
    fn locales_have_their_language() {
        assert_eq!(Language::of("es-MX"), Some(Language::Spanish));
        assert_eq!(Language::of("pt_BR.UTF-8"), Some(Language::Portuguese));
        assert_eq!(Language::of("in"), Some(Language::Indonesian));
        assert_eq!(Language::first_of(["fr-FR", "id-ID"]), Language::Indonesian);
        assert_eq!(Language::first_of(["C"]), Language::English);
    }
}
