//! Canonical XML 1.0 (inclusive, W3C REC-xml-c14n-20010315), with comments.
//!
//! Canonicalises a whole document or one element's subtree, optionally leaving out an element
//! (the enveloped-signature transform). Built on `roxmltree`, which already applies the XML
//! normalisations C14N assumes (line endings, attribute-value normalisation, entities).

use roxmltree::{Node, NodeType};

use crate::{Error, Result};

/// Canonicalises `xml`.
///
/// - `apex`: index (in document order among elements) of the element whose subtree to
///   output, or `None` for the whole document.
/// - `exclude`: predicate for elements to omit entirely (with their subtree).
///
/// Comments are kept (`#WithComments`); use [`canonicalize_without_comments`] for plain C14N.
pub fn canonicalize(
    xml: &str,
    apex: Option<&dyn Fn(Node) -> bool>,
    exclude: Option<&dyn Fn(Node) -> bool>,
) -> Result<Vec<u8>> {
    canonicalize_impl(xml, apex, exclude, true)
}

/// Plain Canonical XML 1.0 (comments removed), the method DCP signatures declare.
pub fn canonicalize_without_comments(
    xml: &str,
    apex: Option<&dyn Fn(Node) -> bool>,
    exclude: Option<&dyn Fn(Node) -> bool>,
) -> Result<Vec<u8>> {
    canonicalize_impl(xml, apex, exclude, false)
}

fn canonicalize_impl(
    xml: &str,
    apex: Option<&dyn Fn(Node) -> bool>,
    exclude: Option<&dyn Fn(Node) -> bool>,
    comments: bool,
) -> Result<Vec<u8>> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| Error::Xml(e.to_string()))?;
    let mut out = String::new();
    let never = |_: Node| false;
    let exclude = exclude.unwrap_or(&never);
    match apex {
        None => {
            // Document: root element plus comments/PIs, separated by line feeds.
            let children: Vec<Node> = doc
                .root()
                .children()
                .filter(|n| !n.is_text() && (comments || !n.is_comment()))
                .collect();
            let root_pos = children.iter().position(Node::is_element);
            for (i, n) in children.iter().enumerate() {
                if let Some(r) = root_pos
                    && i > r
                {
                    out.push('\n');
                }
                node(*n, &mut out, &[], exclude, comments);
                if let Some(r) = root_pos
                    && i < r
                {
                    out.push('\n');
                }
            }
        }
        Some(pred) => {
            let el = doc
                .descendants()
                .find(|n| n.is_element() && pred(*n))
                .ok_or_else(|| Error::Xml("element to canonicalise not found".into()))?;
            node(el, &mut out, &[], exclude, comments);
        }
    }
    Ok(out.into_bytes())
}

/// Namespace declarations already in effect in the output: (prefix, uri).
type Rendered<'a> = Vec<(&'a str, &'a str)>;

fn node<'a>(
    n: Node<'a, 'a>,
    out: &mut String,
    rendered: &[(&'a str, &'a str)],
    exclude: &dyn Fn(Node) -> bool,
    comments: bool,
) {
    match n.node_type() {
        NodeType::Element => {
            if exclude(n) {
                return;
            }
            element(n, out, rendered, exclude, comments);
        }
        NodeType::Text => escape_text(n.text().unwrap_or_default(), out),
        NodeType::Comment if !comments => {}
        NodeType::Comment => {
            out.push_str("<!--");
            out.push_str(n.text().unwrap_or_default());
            out.push_str("-->");
        }
        NodeType::PI => {
            if let Some(pi) = n.pi() {
                out.push_str("<?");
                out.push_str(pi.target);
                if let Some(v) = pi.value {
                    out.push(' ');
                    out.push_str(v);
                }
                out.push_str("?>");
            }
        }
        NodeType::Root => {}
    }
}

fn element<'a>(
    n: Node<'a, 'a>,
    out: &mut String,
    rendered: &[(&'a str, &'a str)],
    exclude: &dyn Fn(Node) -> bool,
    comments: bool,
) {
    let name = qualified_name(n, n.tag_name().namespace(), n.tag_name().name());

    // Namespace nodes: every in-scope namespace not already rendered identically by an
    // output ancestor. For the apex element nothing is rendered yet, so all are emitted.
    let mut ns: Vec<(&str, &str)> = n
        .namespaces()
        .map(|ns| (ns.name().unwrap_or(""), ns.uri()))
        .filter(|(p, _)| *p != "xml")
        .filter(|decl| !rendered.contains(decl))
        .collect();
    // A default namespace that is empty and was never declared needs no undeclaration.
    ns.retain(|(p, u)| {
        !(p.is_empty() && u.is_empty() && !rendered.iter().any(|(rp, _)| rp.is_empty()))
    });
    ns.sort_by(|a, b| a.0.cmp(b.0));

    let mut attrs: Vec<(String, &str, &str)> = n
        .attributes()
        .map(|a| {
            let q = qualified_name(n, a.namespace(), a.name());
            (q, a.namespace().unwrap_or(""), a.value())
        })
        .collect();
    // Sort by namespace URI, then local name (unqualified attributes have an empty URI).
    attrs.sort_by(|a, b| (a.1, local(&a.0)).cmp(&(b.1, local(&b.0))));

    out.push('<');
    out.push_str(&name);
    for (prefix, uri) in &ns {
        if prefix.is_empty() {
            out.push_str(" xmlns=\"");
        } else {
            out.push_str(" xmlns:");
            out.push_str(prefix);
            out.push_str("=\"");
        }
        escape_attr(uri, out);
        out.push('"');
    }
    for (q, _, v) in &attrs {
        out.push(' ');
        out.push_str(q);
        out.push_str("=\"");
        escape_attr(v, out);
        out.push('"');
    }
    out.push('>');

    let mut now: Rendered = rendered.to_vec();
    for decl in &ns {
        now.retain(|(p, _)| p != &decl.0);
        now.push(*decl);
    }
    for child in n.children() {
        node(child, out, &now, exclude, comments);
    }
    out.push_str("</");
    out.push_str(&name);
    out.push('>');
}

fn local(q: &str) -> &str {
    q.rsplit(':').next().unwrap_or(q)
}

fn qualified_name(n: Node, ns: Option<&str>, local: &str) -> String {
    match ns.and_then(|uri| n.lookup_prefix(uri)) {
        Some(prefix) if !prefix.is_empty() => format!("{prefix}:{local}"),
        _ => local.to_string(),
    }
}

fn escape_text(s: &str, out: &mut String) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#xD;"),
            c => out.push(c),
        }
    }
}

fn escape_attr(s: &str, out: &mut String) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '"' => out.push_str("&quot;"),
            '\t' => out.push_str("&#x9;"),
            '\n' => out.push_str("&#xA;"),
            '\r' => out.push_str("&#xD;"),
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c14n(xml: &str) -> String {
        String::from_utf8(canonicalize(xml, None, None).unwrap()).unwrap()
    }

    /// Examples adapted from the C14N recommendation, section 3.
    #[test]
    fn w3c_examples() {
        // 3.3 Start and end tags: attribute order, empty elements, whitespace in tags.
        let input = "<?xml version=\"1.0\"?>\n<doc>\n   <e1   />\n   <e2   ></e2>\n   <e3   name = \"elem3\"   id=\"elem3\"   />\n</doc>";
        assert_eq!(
            c14n(input),
            "<doc>\n   <e1></e1>\n   <e2></e2>\n   <e3 id=\"elem3\" name=\"elem3\"></e3>\n</doc>"
        );

        // 3.4 Character modifications: entities expanded, specials escaped.
        let input = "<doc><text>First line&#x0d;&#10;Second line</text><value>&#x32;</value><compute><![CDATA[value>\"0\" && value<\"10\" ?\"valid\":\"error\"]]></compute></doc>";
        assert_eq!(
            c14n(input),
            "<doc><text>First line&#xD;\nSecond line</text><value>2</value><compute>value&gt;\"0\" &amp;&amp; value&lt;\"10\" ?\"valid\":\"error\"</compute></doc>"
        );
    }

    #[test]
    fn comments_kept_or_dropped() {
        let input = "<!--a--><r><!--b--><x/></r>";
        assert_eq!(c14n(input), "<!--a-->\n<r><!--b--><x></x></r>");
        let plain = canonicalize_without_comments(input, None, None).unwrap();
        assert_eq!(String::from_utf8(plain).unwrap(), "<r><x></x></r>");
    }

    #[test]
    fn namespaces_sorted_and_not_repeated() {
        let input = r#"<a xmlns="http://d" xmlns:z="http://z" xmlns:b="http://b" z:k="1" j="2"><c xmlns:b="http://b"/></a>"#;
        assert_eq!(
            c14n(input),
            r#"<a xmlns="http://d" xmlns:b="http://b" xmlns:z="http://z" j="2" z:k="1"><c></c></a>"#
        );
    }

    #[test]
    fn apex_carries_inherited_namespaces_and_exclusion_works() {
        let input = r#"<r xmlns="http://cpl" xmlns:ds="http://dsig"><x>1</x><ds:S><ds:I a="b">t</ds:I></ds:S></r>"#;
        let apex = |n: Node| n.tag_name().name() == "I";
        let si = canonicalize(input, Some(&apex), None).unwrap();
        assert_eq!(
            String::from_utf8(si).unwrap(),
            r#"<ds:I xmlns="http://cpl" xmlns:ds="http://dsig" a="b">t</ds:I>"#
        );

        let drop_sig = |n: Node| n.tag_name().name() == "S";
        let doc = canonicalize(input, None, Some(&drop_sig)).unwrap();
        assert_eq!(
            String::from_utf8(doc).unwrap(),
            r#"<r xmlns="http://cpl" xmlns:ds="http://dsig"><x>1</x></r>"#
        );
    }
}
