//! A setup: the programs of a kind of ledger (a workshop's, a clinic's…), as their sources, in one
//! file of JSON, which web pages offer and ledgers are founded from, in the admin app and on the
//! service. It has no entries, members nor keys: whoever founds a ledger from one starts it empty.

use crate::{
    LedgerStore,
    programs::{Files, LANGUAGE, Program, ordered},
};
use almanac::{Module, ModuleHash, Modules, Rule, Source};
use almanac_node::{Ledger, Library};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};

/// The version of the format, which a setup names.
pub const FORMAT: u32 = 1;
/// The most a setup may be, in bytes.
pub const MAX_SIZE: usize = 1024 * 1024;
/// The most programs one may have.
const MAX_FILES: usize = 24;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Setup {
    #[serde(rename = "almanac_setup")]
    pub format: u32,
    /// what it's for ("Car workshop")
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// who may write what, if not anyone anything
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// the sources of its programs, by file
    pub files: Files,
}

impl Setup {
    /// Reads a setup, and checks it's one a ledger can be founded from.
    pub fn parse(json: &[u8]) -> Result<Setup, String> {
        if json.len() > MAX_SIZE {
            return Err("That's too big to be a setup.".into());
        }
        let setup: Setup =
            serde_json::from_slice(json).map_err(|e| format!("That isn't a setup: {e}"))?;
        setup.check()?;
        Ok(setup)
    }

    pub fn check(&self) -> Result<(), String> {
        if self.format != FORMAT {
            return Err(format!(
                "That setup is of format {}, and this reads {FORMAT}.",
                self.format
            ));
        }
        if self.files.len() > MAX_FILES || self.files.values().map(String::len).sum::<usize>() > MAX_SIZE {
            return Err("That setup has too much in it.".into());
        }
        for file in self.files.keys() {
            Program::of_file(file)?;
        }
        if !self.files.contains_key(&Program::State.file()) {
            return Err("That setup has no state module, state.rs.".into());
        }
        if let Some(rule) = &self.rule {
            Rule::check(rule).map_err(|e| format!("That setup's rule doesn't compile: {e}"))?;
        }
        Ok(())
    }

    /// Founds a ledger called `name` from it, with what each of its files compiled to.
    pub fn found<S: LedgerStore>(
        &self,
        library: &Library<S>,
        me: &str,
        name: &str,
        mut built: BTreeMap<String, Vec<u8>>,
    ) -> Result<Arc<Ledger<S>>, String> {
        self.check()?;
        let state = (built.remove(&Program::State.file())).ok_or("Its state wasn't compiled.")?;
        let (mut views, mut reports, mut schema) = (Vec::new(), Vec::new(), None);
        let (mut modules, mut sources) = (Modules::new(), Vec::new());
        for file in ordered(&self.files) {
            let text = self.files[&file].clone().into_bytes();
            sources.push(Source {
                file: file.clone(),
                language: LANGUAGE.into(),
                text: ModuleHash::of(&text),
            });
            modules.insert(ModuleHash::of(&text), text);
            let program = Program::of_file(&file)?;
            if program == Program::State {
                continue;
            }
            let wasm = (built.remove(&file)).ok_or_else(|| format!("{file} wasn't compiled."))?;
            match program {
                Program::State => {}
                Program::Schema => schema = Some(ModuleHash::of(&wasm)),
                Program::View(name) => views.push(Module::new(&name, &wasm)),
                Program::Report(name) => reports.push(Module::new(&name, &wasm)),
            }
            modules.insert(ModuleHash::of(&wasm), wasm);
        }
        library
            .found_with(name, me, state, modules, |c| {
                (c.views, c.reports, c.schema, c.sources) = (views, reports, schema, sources);
                if let Some(rule) = &self.rule {
                    c.rule = rule.clone();
                }
            })
            .map_err(|e| format!("{e:#}"))
    }
}

/// Where the setup that `text` names is: a page that offers one has it beside it, as
/// `setup.json`, so `mechanic.example.com` is `https://mechanic.example.com/setup.json`.
pub fn address(text: &str) -> String {
    let text = text.trim();
    let url = match text.contains("://") {
        true => text.to_string(),
        false => format!("https://{text}"),
    };
    let url = url.split(['?', '#']).next().unwrap_or_default();
    match url.ends_with(".json") {
        true => url.to_string(),
        false => format!("{}/setup.json", url.trim_end_matches('/')),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_setups() {
        let setup = Setup {
            format: FORMAT,
            name: "Workshop".into(),
            description: String::new(),
            rule: None,
            files: crate::programs::starting_files(),
        };
        let json = serde_json::to_vec(&setup).unwrap();
        assert_eq!(Setup::parse(&json).unwrap(), setup);
        assert!(Setup::parse(b"{}").is_err());
        let newer = Setup { format: 2, ..setup.clone() };
        assert!(newer.check().is_err());
        let mut odd = setup.clone();
        odd.files.insert("../state.rs".into(), String::new());
        assert!(odd.check().is_err());
        let mut stateless = setup;
        stateless.files.remove("state.rs");
        assert!(stateless.check().is_err());
    }

    #[test]
    fn finds_the_setup_beside_its_page() {
        for (text, url) in [
            ("shop.example.com", "https://shop.example.com/setup.json"),
            ("https://shop.example.com/", "https://shop.example.com/setup.json"),
            ("http://localhost:8000/shop/?a=b", "http://localhost:8000/shop/setup.json"),
            ("https://example.com/a.json", "https://example.com/a.json"),
        ] {
            assert_eq!(address(text), url);
        }
    }
}
