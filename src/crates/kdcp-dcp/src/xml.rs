//! A minimal, deterministic XML writer: two-space indentation, escaped text and attributes.

pub struct XmlWriter {
    out: String,
    depth: usize,
}

impl XmlWriter {
    pub fn new() -> Self {
        XmlWriter {
            out: String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"),
            depth: 0,
        }
    }

    fn indent(&mut self) {
        for _ in 0..self.depth {
            self.out.push_str("  ");
        }
    }

    /// `<tag attr="v">` on its own line; children follow until [`close`](Self::close).
    pub fn open(&mut self, tag: &str, attrs: &[(&str, &str)]) -> &mut Self {
        self.indent();
        self.out.push('<');
        self.out.push_str(tag);
        push_attrs(&mut self.out, attrs);
        self.out.push_str(">\n");
        self.depth += 1;
        self
    }

    pub fn close(&mut self, tag: &str) -> &mut Self {
        self.depth -= 1;
        self.indent();
        self.out.push_str("</");
        self.out.push_str(tag);
        self.out.push_str(">\n");
        self
    }

    /// `<tag>text</tag>` on one line.
    pub fn leaf(&mut self, tag: &str, text: &str) -> &mut Self {
        self.leaf_attrs(tag, &[], text)
    }

    pub fn leaf_attrs(&mut self, tag: &str, attrs: &[(&str, &str)], text: &str) -> &mut Self {
        self.indent();
        self.out.push('<');
        self.out.push_str(tag);
        push_attrs(&mut self.out, attrs);
        self.out.push('>');
        escape_into(text, &mut self.out, false);
        self.out.push_str("</");
        self.out.push_str(tag);
        self.out.push_str(">\n");
        self
    }

    /// Writes `tag` only when `text` is present.
    pub fn opt_leaf(&mut self, tag: &str, text: Option<&str>) -> &mut Self {
        if let Some(t) = text {
            self.leaf(tag, t);
        }
        self
    }

    /// XML made elsewhere, on a line of its own.
    pub fn raw(&mut self, xml: &str) -> &mut Self {
        self.indent();
        self.out.push_str(xml);
        self.out.push('\n');
        self
    }

    /// `<tag/>`
    pub fn empty(&mut self, tag: &str) -> &mut Self {
        self.indent();
        self.out.push('<');
        self.out.push_str(tag);
        self.out.push_str("/>\n");
        self
    }

    pub fn finish(self) -> String {
        debug_assert_eq!(self.depth, 0, "unclosed elements");
        self.out
    }
}

impl Default for XmlWriter {
    fn default() -> Self {
        Self::new()
    }
}

fn push_attrs(out: &mut String, attrs: &[(&str, &str)]) {
    for (k, v) in attrs {
        out.push(' ');
        out.push_str(k);
        out.push_str("=\"");
        escape_into(v, out, true);
        out.push('"');
    }
}

fn escape_into(s: &str, out: &mut String, attr: bool) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attr => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
}

/// `urn:uuid:<uuid>`, the form every DCP identifier uses.
pub fn urn(id: kdcp_core::Uuid) -> String {
    format!("urn:uuid:{id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_nested_and_escaped() {
        let mut w = XmlWriter::new();
        w.open("A", &[("x", "1 & \"2\"")])
            .leaf("B", "a<b")
            .empty("C")
            .close("A");
        assert_eq!(
            w.finish(),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<A x=\"1 &amp; &quot;2&quot;\">\n  <B>a&lt;b</B>\n  <C/>\n</A>\n"
        );
    }
}
