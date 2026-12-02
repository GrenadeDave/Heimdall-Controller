//! A small streaming XML walker over `quick-xml`.
//!
//! Space Engineers sector files are often hundreds of megabytes, so the reader
//! never builds a DOM. A handler sees each element start (with its attributes)
//! and each element end (with the element's own text), plus the path of local
//! element names from the document root.

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use std::io::BufRead;

/// Attributes of one start tag, by local name (`xsi:type` is `type`).
pub struct Attrs<'a> {
    start: &'a BytesStart<'a>,
}

impl Attrs<'_> {
    pub fn get(&self, local: &str) -> Option<String> {
        self.start.attributes().flatten().find_map(|attr| {
            (attr.key.local_name().as_ref() == local.as_bytes())
                .then(|| String::from_utf8_lossy(&attr.value).into_owned())
        })
    }

    /// `x`, `y`, `z` attributes as a vector, as SE writes `Position` and `Min`.
    pub fn vector(&self) -> Option<[f64; 3]> {
        let axis = |name| self.get(name)?.trim().parse::<f64>().ok();
        Some([axis("x")?, axis("y")?, axis("z")?])
    }
}

pub trait Handler {
    fn start(&mut self, path: &[String], attrs: &Attrs<'_>);
    fn end(&mut self, path: &[String], text: &str);
}

#[derive(Debug)]
pub struct XmlError(pub String);

/// Walks the whole document. `path` passed to the handler includes the
/// current element as its last entry.
pub fn walk<R: BufRead>(input: R, handler: &mut impl Handler) -> Result<(), XmlError> {
    let mut reader = Reader::from_reader(input);
    reader.config_mut().trim_text(false);
    let mut buf = Vec::with_capacity(4096);
    let mut path: Vec<String> = Vec::with_capacity(16);
    let mut texts: Vec<String> = Vec::with_capacity(16);
    loop {
        let event = reader.read_event_into(&mut buf).map_err(|error| {
            XmlError(format!(
                "XML error near byte {}: {error}",
                reader.buffer_position()
            ))
        })?;
        match event {
            Event::Start(start) => {
                path.push(String::from_utf8_lossy(start.local_name().as_ref()).into_owned());
                texts.push(String::new());
                handler.start(&path, &Attrs { start: &start });
            }
            Event::Empty(start) => {
                path.push(String::from_utf8_lossy(start.local_name().as_ref()).into_owned());
                handler.start(&path, &Attrs { start: &start });
                handler.end(&path, "");
                path.pop();
            }
            Event::End(_) => {
                let text = texts.pop().unwrap_or_default();
                handler.end(&path, &text);
                path.pop();
            }
            Event::Text(text) => {
                if let Some(current) = texts.last_mut() {
                    current.push_str(&text.decode().map_err(|e| XmlError(e.to_string()))?);
                }
            }
            Event::CData(data) => {
                if let Some(current) = texts.last_mut() {
                    current.push_str(&String::from_utf8_lossy(&data));
                }
            }
            Event::GeneralRef(reference) => {
                if let Some(current) = texts.last_mut() {
                    if let Ok(Some(ch)) = reference.resolve_char_ref() {
                        current.push(ch);
                    } else {
                        let name = reference.decode().map_err(|e| XmlError(e.to_string()))?;
                        current.push_str(match name.as_ref() {
                            "amp" => "&",
                            "lt" => "<",
                            "gt" => ">",
                            "quot" => "\"",
                            "apos" => "'",
                            _ => "",
                        });
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    if !path.is_empty() {
        return Err(XmlError("The XML document ended inside an element.".into()));
    }
    Ok(())
}
