//! The little XML that the control connection needs: one element after the other on an open
//! stream, where only the end of an element shows that a message is complete.

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Element {
    pub name: String,
    attrs: Vec<(String, String)>,
    pub children: Vec<Element>,
    pub text: String,
}

impl Element {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    pub fn number(&self, name: &str) -> Option<f64> {
        self.attr(name)?.trim().parse().ok().filter(|n: &f64| n.is_finite())
    }

    pub fn child(&self, name: &str) -> Option<&Element> {
        self.children.iter().find(|c| c.name == name)
    }
}

pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Not allowed in XML at all, or turned into spaces inside an attribute
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let decoded = rest.find(';').and_then(|end| {
            let c = match &rest[1..end] {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                n => {
                    let code = n.strip_prefix('#')?;
                    let code = match code.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16),
                        None => code.parse(),
                    };
                    char::from_u32(code.ok()?)?
                }
            };
            Some((c, end + 1))
        });
        let (c, used) = decoded.unwrap_or(('&', 1));
        out.push(c);
        rest = &rest[used..];
    }
    out + rest
}

/// Takes the first complete element off the front of `buffer`. `None` when more has to arrive.
pub fn take_element(buffer: &mut Vec<u8>) -> Option<Element> {
    let mut open: Vec<Element> = Vec::new();
    let mut at = 0;
    loop {
        let start = at + buffer[at..].iter().position(|b| *b == b'<')?;
        if let Some(e) = open.last_mut() {
            e.text.push_str(&unescape(&String::from_utf8_lossy(&buffer[at..start])));
        }
        let rest = &buffer[start..];
        if let Some((prefix, end)) = [("<?", "?>"), ("<!--", "-->"), ("<![CDATA[", "]]>"), ("<!", ">")]
            .into_iter()
            .find(|(prefix, _)| rest.starts_with(prefix.as_bytes()))
        {
            let len = prefix.len() + find(&rest[prefix.len()..], end.as_bytes())?;
            if let (true, Some(e)) = (prefix == "<![CDATA[", open.last_mut()) {
                e.text.push_str(&String::from_utf8_lossy(&rest[prefix.len()..len]));
            }
            at = start + len + end.len();
            continue;
        }
        let end = start + tag_end(rest)?;
        let tag = String::from_utf8_lossy(&buffer[start + 1..end]).into_owned();
        at = end + 1;
        let done = if tag.starts_with('/') {
            open.pop()
        } else {
            let (body, empty) = match tag.strip_suffix('/') {
                Some(body) => (body, true),
                None => (tag.as_str(), false),
            };
            let element = parse_tag(body);
            if empty {
                Some(element)
            } else {
                open.push(element);
                None
            }
        };
        if let Some(element) = done {
            match open.last_mut() {
                Some(parent) => parent.children.push(element),
                None => {
                    buffer.drain(..at);
                    return Some(element);
                }
            }
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// The position of the `>` that ends the tag; one inside quotes does not.
fn tag_end(tag: &[u8]) -> Option<usize> {
    let mut quote = None;
    tag.iter().position(|b| {
        match quote {
            Some(q) if q == *b => quote = None,
            Some(_) => {}
            None if matches!(b, b'"' | b'\'') => quote = Some(*b),
            None => return *b == b'>',
        }
        false
    })
}

fn parse_tag(tag: &str) -> Element {
    let name_end = tag.find(char::is_whitespace).unwrap_or(tag.len());
    let mut element = Element { name: tag[..name_end].to_string(), ..Default::default() };
    let mut rest = &tag[name_end..];
    while let Some(eq) = rest.find('=') {
        let name = rest[..eq].trim().to_string();
        let value = rest[eq + 1..].trim_start();
        let Some(quote) = value.chars().next().filter(|c| matches!(c, '"' | '\'')) else { break };
        let Some(end) = value[1..].find(quote) else { break };
        element.attrs.push((name, unescape(&value[1..end + 1])));
        rest = &value[end + 2..];
    }
    element
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elements_come_off_the_stream_one_at_a_time() {
        let stream = concat!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<Status state=\"2\" track='1'>\n",
            "<metadata uri=\"file://D:\\音樂\\A &amp; B > C.flac\" song=\"&#x4E00;&quot;\"/></Status>\n",
            "<?xml version=\"1.0\"?><Play result=\"Error\">no <![CDATA[<output>]]> &lt;1&gt;</Play><Stop result=\"OK\"/>"
        )
        .as_bytes();
        // However the bytes are split, the result is the same
        for chunk in [1, 7, stream.len()] {
            let (mut buffer, mut got) = (Vec::new(), Vec::new());
            for part in stream.chunks(chunk) {
                buffer.extend_from_slice(part);
                while let Some(e) = take_element(&mut buffer) {
                    got.push(e);
                }
            }
            assert_eq!(got.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["Status", "Play", "Stop"]);
            assert_eq!((got[0].number("state"), got[0].attr("track")), (Some(2.0), Some("1")));
            let meta = got[0].child("metadata").unwrap();
            assert_eq!(meta.attr("uri"), Some("file://D:\\音樂\\A & B > C.flac"));
            assert_eq!(meta.attr("song"), Some("一\""));
            assert_eq!(got[1].text, "no <output> <1>");
            assert!(buffer.is_empty());
        }
    }

    #[test]
    fn escaped_text_survives_the_way_there_and_back() {
        let name = "R&B <\"live\"> 'x' &amp; ü 音";
        let mut buffer = format!("<A uri=\"{}\"/>", escape(name)).into_bytes();
        assert_eq!(take_element(&mut buffer).unwrap().attr("uri"), Some(name));
        assert_eq!(escape("a\nb"), "a b");
    }
}
