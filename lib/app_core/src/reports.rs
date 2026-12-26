//! The ledgers' reports (see [`almanac_common::report`]): the parameters each takes, which the UI
//! asks for in a form, and the file it makes from their values, which the UI shares.
//!
//! On the desktop each ledger's reports are served over HTTP too, on this device only
//! (`127.0.0.1`), at a port of the ledger's own that comes from its name: the UI opens a
//! report's address in the browser, `http://127.0.0.1:<port>/<report>?<parameters>`, which asks
//! for the parameters it needs, as servers do, and shows the file. `/` lists the reports.

use almanac_i18n::t;
use crate::{AppError, Ledger, Library, failed};
use almanac::{LedgerId, ReportError, ReportHost, ReportModule};
use almanac_common::report::{Param, Params, ReportFile, escape_html, form_page};
use almanac_node::{library::lock, reports::LedgerSource};
use std::{
    collections::HashMap,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

/// The ports the ledgers' reports are served at are this, and up to [`PORTS`] more.
const FIRST_PORT: u16 = 20_000;
const PORTS: u16 = 40_000;
/// The most a request's head may be.
const MAX_HEAD: usize = 16 * 1024;

/// Runs the ledgers' reports, and serves them on the desktop.
pub struct Reports {
    host: ReportHost,
    library: Arc<Library>,
    /// the ledgers whose reports are served, and at which port
    served: Mutex<HashMap<LedgerId, u16>>,
}

impl Reports {
    pub fn new(library: Arc<Library>) -> Result<Reports, AppError> {
        Ok(Reports {
            host: ReportHost::new()?,
            library,
            served: Mutex::default(),
        })
    }

    /// The names of `ledger`'s reports, in its config's order.
    pub fn names(ledger: &Ledger) -> Vec<String> {
        ledger
            .config()
            .reports
            .iter()
            .map(|r| r.name.clone())
            .collect()
    }

    fn module(&self, ledger: &Ledger, name: &str) -> Result<ReportModule, AppError> {
        match almanac_node::reports::report(&self.host, ledger, name) {
            None => Err(failed(t!("no-such-report", name = name))),
            Some(Err(err)) => Err(failed(err.to_string())),
            Some(Ok(module)) => Ok(module),
        }
    }

    /// The parameters `ledger`'s report called `name` takes. Blocks while it runs.
    pub fn params(&self, ledger: &Arc<Ledger>, name: &str) -> Result<Vec<Param>, AppError> {
        let module = self.module(ledger, name)?;
        self.host
            .params(&module, LedgerSource(ledger.clone()))
            .map_err(|e| failed(e.to_string()))
    }

    /// The file `ledger`'s report called `name` makes from `params`. Blocks while it runs.
    pub fn make(
        &self,
        ledger: &Arc<Ledger>,
        name: &str,
        params: &Params,
    ) -> Result<ReportFile, AppError> {
        let module = self.module(ledger, name)?;
        self.host
            .run(&module, LedgerSource(ledger.clone()), params)
            .map_err(|e| failed(e.to_string()))
    }

    /// Where `ledger`'s report called `name` is served with `params`, serving its reports first
    /// if they aren't yet.
    pub fn address(
        self: &Arc<Self>,
        ledger: &Ledger,
        name: &str,
        params: &Params,
    ) -> Result<String, AppError> {
        let port = self.serve(ledger)?;
        let query = params.to_query();
        let query = if query.is_empty() {
            query
        } else {
            format!("?{query}")
        };
        Ok(format!("http://127.0.0.1:{port}/{name}{query}"))
    }

    /// Serves `ledger`'s reports, unless they're served already: at which port.
    pub fn serve(self: &Arc<Self>, ledger: &Ledger) -> Result<u16, AppError> {
        if let Some(port) = lock(&self.served).get(&ledger.id) {
            return Ok(*port);
        }
        let name = ledger.name();
        let port = port_of(&name);
        let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|e| {
            failed(t!(
                "cannot-serve",
                ledger = name,
                port = port.to_string(),
                why = e.to_string()
            ))
        })?;
        lock(&self.served).insert(ledger.id, port);
        let (reports, id) = (self.clone(), ledger.id);
        thread::Builder::new()
            .name(format!("reports-{port}"))
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    let reports = reports.clone();
                    let _ = thread::Builder::new()
                        .name("report".into())
                        .spawn(move || reports.answer(stream, id, port));
                }
            })
            .map_err(|e| failed(e.to_string()))?;
        Ok(port)
    }

    /// Serves the reports of every ledger there is. Those that can't be (their port is taken)
    /// are left out.
    pub fn serve_all(self: &Arc<Self>) {
        for ledger in self.library.list() {
            if let Err(err) = self.serve(&ledger) {
                eprintln!("{err}");
            }
        }
    }

    /// Answers one request for a report of the ledger `id`, served at `port`.
    fn answer(&self, mut stream: TcpStream, id: LedgerId, port: u16) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let response = match read_head(&mut stream) {
            Some(head) => self.respond(&head, id, port),
            None => Response::text(400, "Bad request"),
        };
        let _ = response.write(&mut stream);
    }

    fn respond(&self, head: &str, id: LedgerId, port: u16) -> Response {
        let mut lines = head.lines();
        let mut first = lines.next().unwrap_or_default().split_whitespace();
        let (method, target) = (
            first.next().unwrap_or_default(),
            first.next().unwrap_or("/"),
        );
        if method != "GET" && method != "HEAD" {
            return Response::text(405, "Only GET");
        }
        // only what's asked for at this address, which keeps other sites' pages from reading
        // reports through names of theirs that lead here
        let host = lines
            .filter_map(|l| l.split_once(':'))
            .find(|(name, _)| name.trim().eq_ignore_ascii_case("host"))
            .map(|(_, value)| value.trim().to_string())
            .unwrap_or_default();
        if host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
            return Response::text(421, "Not here");
        }
        let Some(ledger) = self.library.get(&id) else {
            return Response::text(404, &t!("ledger-gone"));
        };
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let name = path.trim_matches('/');
        let names = Reports::names(&ledger);
        if name.is_empty() {
            return Response::html(index(&ledger.name(), &names));
        }
        if !names.iter().any(|n| n == name) {
            return Response::text(404, &t!("no-such-report", name = name));
        }
        let params = Params::from_query(query);
        let wanted = match self.params(&ledger, name) {
            Ok(wanted) => wanted,
            Err(err) => return Response::text(500, &err.to_string()),
        };
        if !params.missing(&wanted).is_empty() {
            return Response::html(form_page(name, &wanted, &params));
        }
        let module = match self.module(&ledger, name) {
            Ok(module) => module,
            Err(err) => return Response::text(500, &err.to_string()),
        };
        match self.host.run(&module, LedgerSource(ledger), &params) {
            Ok(file) => Response::file(file),
            Err(ReportError::Refused(why)) => Response::text(400, &why),
            Err(err) => Response::text(500, &t!("report-failed", why = err.to_string())),
        }
    }
}

/// The port a ledger called `name` has its reports served at.
pub fn port_of(name: &str) -> u16 {
    // FNV-1a, which stays the same everywhere and from one version to the next
    let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    FIRST_PORT + (hash % u64::from(PORTS)) as u16
}

/// A request's head: its first line and headers.
fn read_head(stream: &mut TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut buffer = [0; 2048];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let read = stream.read(&mut buffer).ok()?;
        if read == 0 || head.len() + read > MAX_HEAD {
            return None;
        }
        head.extend_from_slice(&buffer[..read]);
    }
    String::from_utf8(head).ok()
}

fn index(ledger: &str, names: &[String]) -> String {
    let links: String = names
        .iter()
        .map(|name| {
            let name = escape_html(name);
            format!("<li><a href=\"/{name}\">{name}</a></li>")
        })
        .collect();
    let body = if names.is_empty() {
        format!("<p>{}</p>", t!("served-none"))
    } else {
        format!("<ul>{links}</ul>")
    };
    format!(
        "<!doctype html><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <title>{ledger}</title><style>body{{font-family:system-ui,sans-serif;max-width:32rem;\
         margin:2rem auto;padding:0 1rem}}@media (prefers-color-scheme:dark){{body{{\
         background:#111;color:#eee}}a{{color:#8bf}}}}</style><h1>{ledger}</h1>{body}",
        ledger = escape_html(ledger)
    )
}

struct Response {
    status: u16,
    content_type: String,
    /// the file's name, for a file a report made
    file: Option<String>,
    body: Vec<u8>,
}

impl Response {
    fn text(status: u16, text: &str) -> Response {
        Response {
            status,
            content_type: "text/plain; charset=utf-8".into(),
            file: None,
            body: text.as_bytes().to_vec(),
        }
    }

    fn html(page: String) -> Response {
        Response {
            status: 200,
            content_type: "text/html; charset=utf-8".into(),
            file: None,
            body: page.into_bytes(),
        }
    }

    fn file(file: ReportFile) -> Response {
        Response {
            status: 200,
            file: Some(file.safe_name()),
            content_type: file.content_type,
            body: file.body,
        }
    }

    fn write(&self, stream: &mut TcpStream) -> std::io::Result<()> {
        let reason = match self.status {
            200 => "OK",
            400 => "Bad Request",
            404 => "Not Found",
            405 => "Method Not Allowed",
            421 => "Misdirected Request",
            _ => "Internal Server Error",
        };
        let mut head = format!(
            "HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\n\
             Cache-Control: no-store\r\nConnection: close\r\n",
            self.status,
            self.content_type.replace(['\r', '\n'], ""),
            self.body.len()
        );
        if let Some(file) = &self.file {
            head.push_str(&format!(
                "Content-Disposition: inline; filename=\"{file}\"\r\n"
            ));
        }
        head.push_str("\r\n");
        stream.write_all(head.as_bytes())?;
        stream.write_all(&self.body)?;
        stream.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ledgers_keep_their_ports() {
        assert_eq!(port_of("Flat"), port_of("Flat"));
        assert_ne!(port_of("Flat"), port_of("Shop"));
        for name in ["", "Flat", "a much longer name, with spaces"] {
            assert!((FIRST_PORT..FIRST_PORT + PORTS).contains(&port_of(name)));
        }
    }
}
