//! Just enough PDF for a report: lines of text in Helvetica, on A4 pages added as they fill up.
//! Text is encoded as WinAnsi (Latin-1, mostly): what it can't encode is written as `?`.

/// A4, in points
const WIDTH: f32 = 595.;
const HEIGHT: f32 = 842.;
const MARGIN: f32 = 56.;

pub struct Document {
    pages: Vec<String>,
    /// where the next line goes, from the bottom of the page
    y: f32,
}

impl Document {
    pub fn new() -> Self {
        Document {
            pages: vec![String::new()],
            y: HEIGHT - MARGIN,
        }
    }

    /// Room for a line `height` points high, on a new page if this one is full.
    fn room(&mut self, height: f32) -> f32 {
        if self.y - height < MARGIN {
            self.pages.push(String::new());
            self.y = HEIGHT - MARGIN;
        }
        self.y -= height;
        self.y
    }

    fn text(&mut self, x: f32, y: f32, font: &str, size: f32, text: &str) {
        let page = self.pages.last_mut().expect("there's always a page");
        page.push_str(&format!(
            "BT /{font} {size} Tf {:.1} {y:.1} Td ({}) Tj ET\n",
            MARGIN + x,
            escape(text)
        ));
    }

    pub fn heading(&mut self, text: &str) {
        let y = self.room(24.);
        self.text(0., y, "F2", 18., text);
    }

    pub fn subheading(&mut self, text: &str) {
        let y = self.room(18.);
        self.text(0., y, "F2", 12., text);
    }

    pub fn line(&mut self, text: &str) {
        let y = self.room(15.);
        self.text(0., y, "F1", 10., text);
    }

    /// A line of texts, each at its own distance from the left margin, cut short to fit before
    /// the next.
    pub fn columns(&mut self, columns: &[(String, f32)]) {
        let y = self.room(15.);
        for (i, (text, x)) in columns.iter().enumerate() {
            let until = columns.get(i + 1).map_or(WIDTH - 2. * MARGIN, |(_, x)| *x);
            // Helvetica at 10pt is about 5pt a character on average
            let fits = (((until - x - 8.) / 5.).max(1.)) as usize;
            let text: String = if text.chars().count() > fits {
                text.chars()
                    .take(fits.saturating_sub(1))
                    .chain(['…'])
                    .collect()
            } else {
                text.clone()
            };
            self.text(*x, y, "F1", 10., &text);
        }
    }

    /// A gap the height of a line.
    pub fn gap(&mut self) {
        self.room(8.);
    }

    pub fn finish(self) -> Vec<u8> {
        // objects: 1 catalog, 2 pages, 3 and 4 the fonts, then a page and its contents for
        // each page
        let pages = self.pages.len();
        let mut objects: Vec<Vec<u8>> = Vec::new();
        objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
        let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", 5 + 2 * i)).collect();
        objects.push(
            format!(
                "<< /Type /Pages /Kids [{}] /Count {pages} >>",
                kids.join(" ")
            )
            .into_bytes(),
        );
        for font in ["Helvetica", "Helvetica-Bold"] {
            objects.push(
                format!(
                    "<< /Type /Font /Subtype /Type1 /BaseFont /{font} /Encoding /WinAnsiEncoding >>"
                )
                .into_bytes(),
            );
        }
        for (i, page) in self.pages.iter().enumerate() {
            objects.push(
                format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {WIDTH} {HEIGHT}] \
                     /Resources << /Font << /F1 3 0 R /F2 4 0 R >> >> /Contents {} 0 R >>",
                    6 + 2 * i
                )
                .into_bytes(),
            );
            let content = win_ansi(page);
            let mut stream = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
            stream.extend(content);
            stream.extend(b"\nendstream");
            objects.push(stream);
        }

        let mut out = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
        let mut offsets = Vec::new();
        for (i, object) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend(object);
            out.extend(b"\nendobj\n");
        }
        let xref = out.len();
        out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
        for offset in offsets {
            out.extend(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }
}

/// Escapes what PDF strings can't hold as is.
fn escape(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('(', "\\(")
        .replace(')', "\\)")
        .replace(['\n', '\r'], " ")
}

/// The text as WinAnsi bytes: Latin-1, plus the few characters it puts elsewhere.
fn win_ansi(text: &str) -> Vec<u8> {
    text.chars()
        .map(|c| match c {
            '€' => 0x80,
            '…' => 0x85,
            '–' => 0x96,
            '—' => 0x97,
            '‘' => 0x91,
            '’' => 0x92,
            '“' => 0x93,
            '”' => 0x94,
            '•' => 0x95,
            '−' => b'-',
            c if (c as u32) < 0x80 || (0xa0..=0xff).contains(&(c as u32)) => c as u32 as u8,
            _ => b'?',
        })
        .collect()
}
