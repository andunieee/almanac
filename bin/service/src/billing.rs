//! What users pay for, by the month: the fuel their state modules and views burn (wasm
//! instructions, roughly), the bytes their ledgers keep (states and the entries' log, measured
//! every so often and charged for the time they're kept), the state modules and views compiled for
//! them, and the tokens the models that write those read and write.
//!
//! Usage is counted as it happens (see `meter`), as whole numbers per user, month, ledger and
//! [`Metric`]; an invoice prices it. Each month starts with a free credit, and each user sets
//! the most they'll spend in one: past it, what costs more is refused (HTTP 402) until the
//! month ends or they raise it.

use serde::{Deserialize, Serialize};

/// What's counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    /// fuel the ledgers' state modules burned on entries: added here, synced from peers, replayed
    Fuel,
    /// fuel views burned answering requests
    ViewFuel,
    /// fuel state modules burned being tried while a model wrote them
    TryFuel,
    /// bytes of states (and their snapshots) kept, times the seconds they were kept
    StateByteSeconds,
    /// bytes of the entries' log kept, times the seconds they were kept
    LogByteSeconds,
    /// state modules and views compiled
    Compiles,
    /// tokens models read
    LlmInput,
    /// tokens models wrote
    LlmOutput,
}

impl Metric {
    pub const ALL: [Metric; 8] = [
        Metric::Fuel,
        Metric::ViewFuel,
        Metric::TryFuel,
        Metric::StateByteSeconds,
        Metric::LogByteSeconds,
        Metric::Compiles,
        Metric::LlmInput,
        Metric::LlmOutput,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Metric::Fuel => "fuel",
            Metric::ViewFuel => "view_fuel",
            Metric::TryFuel => "try_fuel",
            Metric::StateByteSeconds => "state_byte_seconds",
            Metric::LogByteSeconds => "log_byte_seconds",
            Metric::Compiles => "compiles",
            Metric::LlmInput => "llm_input",
            Metric::LlmOutput => "llm_output",
        }
    }

    pub fn parse(name: &str) -> Option<Metric> {
        Metric::ALL.into_iter().find(|m| m.name() == name)
    }
}

const GIGA: f64 = 1e9;
const MEGA: f64 = 1e6;
/// an average month: 365.25 / 12 days
pub const MONTH_SECS: f64 = 2_629_800.0;

/// What it charges, in US dollars. Read from `RIGATONN_SERVICE_PRICE_<NAME>`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Prices {
    /// per billion units of fuel, of state modules, views and tries alike
    #[serde(default = "default_compute")]
    pub compute: f64,
    /// per GB of states kept for a month
    #[serde(default = "default_state")]
    pub state: f64,
    /// per GB of entries kept for a month
    #[serde(default = "default_log")]
    pub log: f64,
    /// per state module or view compiled
    #[serde(default = "default_compile")]
    pub compile: f64,
    /// per million tokens a model reads
    #[serde(default = "default_llm_input")]
    pub llm_input: f64,
    /// per million tokens a model writes
    #[serde(default = "default_llm_output")]
    pub llm_output: f64,
    /// taken off every month's invoice
    #[serde(default = "default_free")]
    pub free: f64,
    /// the most a new user may spend in a month, until they change it
    #[serde(default = "default_limit")]
    pub default_limit: f64,
}

fn default_compute() -> f64 {
    0.02
}
fn default_state() -> f64 {
    0.50
}
fn default_log() -> f64 {
    0.10
}
fn default_compile() -> f64 {
    0.002
}
fn default_llm_input() -> f64 {
    4.0
}
fn default_llm_output() -> f64 {
    20.0
}
fn default_free() -> f64 {
    1.0
}
fn default_limit() -> f64 {
    10.0
}

impl Default for Prices {
    fn default() -> Self {
        Prices {
            compute: default_compute(),
            state: default_state(),
            log: default_log(),
            compile: default_compile(),
            llm_input: default_llm_input(),
            llm_output: default_llm_output(),
            free: default_free(),
            default_limit: default_limit(),
        }
    }
}

/// A month's usage, priced.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Invoice {
    /// `YYYY-MM`
    pub month: String,
    pub lines: Vec<Line>,
    pub total: f64,
    /// the free credit, as much of it as the total takes
    pub credit: f64,
    /// what's left to pay
    pub due: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Line {
    pub what: String,
    /// in `unit`s
    pub quantity: f64,
    pub unit: String,
    /// per `unit`
    pub price: f64,
    pub amount: f64,
}

impl Prices {
    /// Prices `usage`, each metric's total for `month`.
    pub fn invoice(&self, month: &str, usage: &[(Metric, i64)]) -> Invoice {
        let of = |metric: Metric| {
            usage
                .iter()
                .filter(|(m, _)| *m == metric)
                // from 0.0, as an empty sum of floats is -0.0
                .fold(0.0, |sum, (_, n)| sum + *n as f64)
        };
        let mut lines = Vec::new();
        let mut line = |what: &str, quantity: f64, unit: &str, price: f64| {
            lines.push(Line {
                what: what.into(),
                quantity,
                unit: unit.into(),
                price,
                amount: quantity * price,
            })
        };
        line(
            "State modules' compute",
            of(Metric::Fuel) / GIGA,
            "billion fuel",
            self.compute,
        );
        line(
            "Views' compute",
            of(Metric::ViewFuel) / GIGA,
            "billion fuel",
            self.compute,
        );
        line(
            "State modules tried while written",
            of(Metric::TryFuel) / GIGA,
            "billion fuel",
            self.compute,
        );
        line(
            "States kept",
            of(Metric::StateByteSeconds) / GIGA / MONTH_SECS,
            "GB-month",
            self.state,
        );
        line(
            "Entries kept",
            of(Metric::LogByteSeconds) / GIGA / MONTH_SECS,
            "GB-month",
            self.log,
        );
        line("Compiles", of(Metric::Compiles), "compile", self.compile);
        line(
            "Model input",
            of(Metric::LlmInput) / MEGA,
            "million tokens",
            self.llm_input,
        );
        line(
            "Model output",
            of(Metric::LlmOutput) / MEGA,
            "million tokens",
            self.llm_output,
        );
        let total: f64 = lines.iter().map(|l| l.amount).sum();
        let credit = total.min(self.free);
        Invoice {
            month: month.to_string(),
            lines,
            total,
            credit,
            due: total - credit,
        }
    }
}

/// The month of `secs` (unix seconds, UTC), `YYYY-MM`.
pub fn month_of(secs: u64) -> String {
    // Howard Hinnant's civil_from_days
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn months_are_utc() {
        assert_eq!(month_of(0), "1970-01");
        // 2026-12-31 23:59:59 and a second later
        assert_eq!(month_of(1_798_761_599), "2026-12");
        assert_eq!(month_of(1_798_761_600), "2027-01");
        // a leap day
        assert_eq!(month_of(951_782_400), "2000-02");
    }

    #[test]
    fn invoices_price_usage_and_take_the_credit_off() {
        let prices = Prices::default();
        let gb_month = (GIGA * MONTH_SECS) as i64;
        let invoice = prices.invoice(
            "2026-12",
            &[
                (Metric::Fuel, 30_000_000_000),
                (Metric::Fuel, 20_000_000_000),
                (Metric::StateByteSeconds, 2 * gb_month),
                (Metric::LlmOutput, 100_000),
            ],
        );
        let amount = |what: &str| {
            invoice
                .lines
                .iter()
                .find(|l| l.what == what)
                .unwrap()
                .amount
        };
        assert!((amount("State modules' compute") - 50.0 * 0.02).abs() < 1e-9);
        assert!((amount("States kept") - 2.0 * 0.5).abs() < 1e-9);
        assert!((amount("Model output") - 0.1 * 20.0).abs() < 1e-9);
        assert!((invoice.total - 4.0).abs() < 1e-9);
        assert!((invoice.credit - 1.0).abs() < 1e-9 && (invoice.due - 3.0).abs() < 1e-9);

        let small = prices.invoice("2026-12", &[(Metric::Compiles, 10)]);
        assert!(small.due == 0.0 && (small.credit - 0.02).abs() < 1e-9);
    }
}
