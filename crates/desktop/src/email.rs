//! Reading `.eml` files for "New Task from Email": subject, sender, plain
//! text body, and files — attachments and inline images (screenshots pasted
//! into the mail) alike.

use mail_parser::{MessageParser, MimeHeaders, PartType};
use quarter_core::Millis;

/// Longest body kept for the task description.
const MAX_BODY_CHARS: usize = 8000;
/// Inline images smaller than this are signatures/logos/tracking pixels.
const MIN_INLINE_IMAGE: usize = 12 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmailFile {
    pub name: String,
    pub bytes: Vec<u8>,
    /// Embedded in the body (e.g. a pasted screenshot) rather than attached.
    pub inline: bool,
    /// Included in the task by default.
    pub suggested: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Email {
    pub subject: String,
    pub from_name: String,
    /// Lower-case address; empty if missing.
    pub from_addr: String,
    pub date: Option<Millis>,
    pub body: String,
    pub files: Vec<EmailFile>,
}

impl Email {
    /// Keys for learning where this sender's emails go: the address, then
    /// the domain (unless it is a public mail provider).
    pub fn route_keys(&self) -> Vec<String> {
        route_keys(&self.from_addr)
    }

    /// Task name suggested from the subject.
    pub fn task_name(&self) -> String {
        let mut s = self.subject.trim();
        loop {
            let lower = s.to_ascii_lowercase();
            let Some(rest) = ["re:", "fw:", "fwd:", "aw:", "wg:", "sv:", "tr:"]
                .iter()
                .find(|p| lower.starts_with(*p))
                .map(|p| s[p.len()..].trim_start())
            else {
                break;
            };
            s = rest;
        }
        if s.is_empty() { format!("Email from {}", self.sender()) } else { s.to_string() }
    }

    pub fn sender(&self) -> &str {
        if self.from_name.is_empty() { &self.from_addr } else { &self.from_name }
    }

    /// Description without AI: who/when, then the message.
    pub fn plain_description(&self, date: &str) -> String {
        let from = match (self.from_name.is_empty(), self.from_addr.is_empty()) {
            (false, false) => format!("{} <{}>", self.from_name, self.from_addr),
            (true, false) => self.from_addr.clone(),
            _ => self.from_name.clone(),
        };
        let mut head = format!("From: {from}");
        if !date.is_empty() {
            head.push_str(&format!("\nDate: {date}"));
        }
        if !self.subject.is_empty() {
            head.push_str(&format!("\nSubject: {}", self.subject));
        }
        format!("{head}\n\n{}", self.body)
    }
}

const PUBLIC_DOMAINS: &[&str] = &[
    "gmail.com",
    "googlemail.com",
    "outlook.com",
    "hotmail.com",
    "live.com",
    "msn.com",
    "yahoo.com",
    "icloud.com",
    "me.com",
    "mac.com",
    "aol.com",
    "proton.me",
    "protonmail.com",
    "gmx.com",
    "gmx.de",
    "web.de",
    "fastmail.com",
];

pub fn route_keys(addr: &str) -> Vec<String> {
    let addr = addr.trim().to_ascii_lowercase();
    let mut keys = Vec::new();
    if addr.is_empty() {
        return keys;
    }
    keys.push(addr.clone());
    if let Some((_, domain)) = addr.rsplit_once('@')
        && !domain.is_empty()
        && !PUBLIC_DOMAINS.contains(&domain)
    {
        keys.push(format!("@{domain}"));
    }
    keys
}

pub fn parse(raw: &[u8]) -> Result<Email, String> {
    let msg = MessageParser::default().parse(raw).ok_or("This file isn't a readable email")?;
    if msg.from().is_none() && msg.subject().is_none() {
        return Err("This file isn't a readable email".into());
    }
    let from = msg.from().and_then(|a| a.first());
    let mut body = tidy_body(&msg.body_text(0).map(|b| b.into_owned()).unwrap_or_default());
    if body.chars().count() > MAX_BODY_CHARS {
        body = body.chars().take(MAX_BODY_CHARS).collect::<String>() + "\n…";
    }
    let mut files = Vec::new();
    for (i, part) in msg.parts.iter().enumerate() {
        let ix = i as u32;
        if msg.text_body.contains(&ix) || msg.html_body.contains(&ix) {
            continue;
        }
        let (bytes, inline) = match &part.body {
            PartType::Binary(b) => (b.as_ref(), false),
            PartType::InlineBinary(b) => (b.as_ref(), true),
            // Text attachments (e.g. .csv, .txt) carry a file name.
            PartType::Text(t) | PartType::Html(t) if part.attachment_name().is_some() => {
                (t.as_bytes(), false)
            }
            _ => continue,
        };
        let ctype = part
            .content_type()
            .map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or("")))
            .unwrap_or_default()
            .to_ascii_lowercase();
        let image = ctype.starts_with("image/");
        let inline = inline || (image && part.content_id().is_some());
        let name = part.attachment_name().map(sanitize_name).filter(|n| !n.is_empty());
        let name = name.unwrap_or_else(|| {
            let ext = ctype.rsplit('/').next().filter(|e| !e.is_empty()).unwrap_or("bin");
            let ext = if ext == "jpeg" { "jpg" } else { ext };
            format!("{}-{}.{ext}", if image { "image" } else { "attachment" }, files.len() + 1)
        });
        let suggested = !(inline && image && bytes.len() < MIN_INLINE_IMAGE);
        files.push(EmailFile { name, bytes: bytes.to_vec(), inline, suggested });
    }
    Ok(Email {
        subject: msg.subject().unwrap_or("").trim().to_string(),
        from_name: from.and_then(|a| a.name()).unwrap_or("").trim().to_string(),
        from_addr: from.and_then(|a| a.address()).unwrap_or("").trim().to_ascii_lowercase(),
        date: msg.date().map(|d| d.to_timestamp() * 1000),
        body,
        files,
    })
}

/// Drops trailing whitespace, collapses runs of blank lines and removes
/// `[cid:…]` image placeholders left by HTML-to-text conversion.
fn tidy_body(body: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for line in body.replace("\r\n", "\n").lines() {
        let mut l = line.trim_end().to_string();
        while let Some(start) = l.find("[cid:") {
            match l[start..].find(']') {
                Some(end) => l.replace_range(start..start + end + 1, ""),
                None => break,
            }
        }
        if l.trim().is_empty() && out.last().is_some_and(|p| p.trim().is_empty()) {
            continue;
        }
        out.push(l);
    }
    out.join("\n").trim().to_string()
}

/// File names from mail headers can contain paths or control characters.
fn sanitize_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    base.chars().filter(|c| !c.is_control()).collect::<String>().trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const EML: &str = "From: \"Ada Lovelace\" <Ada@Acme.com>\r\n\
To: me@example.com\r\n\
Subject: RE: Fwd: Header is broken on mobile\r\n\
Date: Thu, 03 Dec 2026 14:05:00 +0000\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"outer\"\r\n\
\r\n\
--outer\r\n\
Content-Type: multipart/related; boundary=\"inner\"\r\n\
\r\n\
--inner\r\n\
Content-Type: text/html; charset=utf-8\r\n\
\r\n\
<p>Hi,</p><p>The header overlaps the menu.</p><img src=\"cid:shot1\"><p>Thanks</p>\r\n\
--inner\r\n\
Content-Type: image/png\r\n\
Content-ID: <shot1>\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
iVBORw0KGgo=\r\n\
--inner--\r\n\
--outer\r\n\
Content-Type: text/csv; name=\"../../data.csv\"\r\n\
Content-Disposition: attachment; filename=\"../../data.csv\"\r\n\
\r\n\
a,b\r\n\
1,2\r\n\
--outer--\r\n";

    #[test]
    fn parses_sender_subject_body_and_files() {
        let e = parse(EML.as_bytes()).unwrap();
        assert_eq!((e.from_name.as_str(), e.from_addr.as_str()), ("Ada Lovelace", "ada@acme.com"));
        assert_eq!(e.task_name(), "Header is broken on mobile");
        assert_eq!(e.date, Some(1_796_306_700_000));
        assert!(e.body.contains("The header overlaps the menu."), "{}", e.body);
        assert!(!e.body.contains("cid:"));
        let names: Vec<_> = e.files.iter().map(|f| (f.name.as_str(), f.inline)).collect();
        assert_eq!(names, [("image-1.png", true), ("data.csv", false)]);
        assert_eq!(e.files[0].bytes[..4], [0x89, b'P', b'N', b'G']);
        // A tiny inline image is probably a logo: offered but not preselected.
        assert!(!e.files[0].suggested && e.files[1].suggested);
        assert!(
            e.plain_description("2026-12-03").starts_with(
                "From: Ada Lovelace <ada@acme.com>\nDate: 2026-12-03\nSubject: RE: Fwd:"
            )
        );
    }

    #[test]
    fn route_keys_skip_public_domains() {
        assert_eq!(route_keys("Ada@Acme.com"), ["ada@acme.com", "@acme.com"]);
        assert_eq!(route_keys("someone@gmail.com"), ["someone@gmail.com"]);
        assert!(route_keys("").is_empty());
    }

    #[test]
    fn rejects_garbage_and_handles_plain_mail() {
        assert!(parse(b"").is_err());
        let plain = "From: x@y.org\r\nSubject: \r\n\r\nJust text\r\n\r\n\r\n\r\nBye\r\n";
        let e = parse(plain.as_bytes()).unwrap();
        assert_eq!(e.body, "Just text\n\nBye");
        assert_eq!(e.task_name(), "Email from x@y.org");
        assert!(e.files.is_empty());
    }
}
