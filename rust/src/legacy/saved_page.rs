//! Text-only reader for the saved Exophase achievement list. The input
//! is never handed to a browser. Links and remote resources are ignored.
use super::{
    review::{date, Reference},
    R,
};
use regex::{Captures, Regex};
use std::{borrow::Cow, sync::LazyLock};

struct Patterns {
    omit: Regex,
    list: Regex,
    attrs: Regex,
    link: Regex,
    tags: Regex,
    entities: Regex,
}

// Only the fixed grammar is shared. Captures, dates and input stay local to each import.
static PATTERNS: LazyLock<Result<Patterns, regex::Error>> = LazyLock::new(|| {
    Ok(Patterns {
        omit: Regex::new(
            r"(?is)<!--.*?-->|<script\b[^>]*>.*?</script\s*>|<style\b[^>]*>.*?</style\s*>",
        )?,
        list: Regex::new(r"(?is)<li\b([^>]*)>(.*?)</li\s*>")?,
        attrs: Regex::new(r#"(?i)(?:^|\s)([a-z][a-z0-9_-]*)\s*=\s*(?:"([^"]*)"|'([^']*)')"#)?,
        link: Regex::new(r"(?is)\baward-title\b[^>]*>\s*<a\b[^>]*>(.*?)</a\s*>")?,
        tags: Regex::new(r"<[^>]*>")?,
        entities: Regex::new(r"&(#?[a-zA-Z0-9]{1,14});")?,
    })
});

fn unescape<'a>(entities: &Regex, s: &'a str) -> Cow<'a, str> {
    if !s.contains('&') {
        return Cow::Borrowed(s);
    }
    entities.replace_all(s, |c: &Captures| {
        let key = &c[1];
        let number = if let Some(n) = key.strip_prefix("#x").or_else(|| key.strip_prefix("#X")) {
            u32::from_str_radix(n, 16).ok()
        } else {
            key.strip_prefix('#').and_then(|n| n.parse::<u32>().ok())
        };
        if let Some(ch) = number.and_then(char::from_u32) {
            return ch.to_string();
        }
        match key {
            "apos" => "'".to_owned(),
            _ => named(key)
                .map(|v| v.to_string())
                .unwrap_or_else(|| c[0].to_owned()),
        }
    })
}

pub(super) fn parse(text: &str, now: u64) -> R<Vec<Reference>> {
    if text.len() > 2 * 1024 * 1024 {
        return Err("Saved page exceeds 2 MB.".into());
    }
    let Patterns {
        omit,
        list,
        attrs,
        link,
        tags,
        entities,
    } = PATTERNS
        .as_ref()
        .map_err(|_| "Could not initialize the saved-page reader.")?;
    let source = omit.replace_all(text, "");
    let mut result = Vec::new();
    for row in list.captures_iter(&source) {
        let (mut earned, mut id, mut points, mut timestamp) = (false, None, 0, None);
        for attr in attrs.captures_iter(&row[1]) {
            let value = unescape(
                entities,
                attr.get(2)
                    .or_else(|| attr.get(3))
                    .map(|m| m.as_str())
                    .unwrap_or_default(),
            );
            match attr[1].to_ascii_lowercase().as_str() {
                "data-award-id" => id = Some(value),
                "class" => {
                    earned = value
                        .split_whitespace()
                        .any(|v| v.eq_ignore_ascii_case("earned"))
                }
                "data-points" => points = value.parse::<u32>().unwrap_or(0),
                "data-earned" => timestamp = Some(value),
                _ => {}
            }
        }
        let Some(id) = id.filter(|_| earned) else {
            continue;
        };
        if result.len() >= 5000 {
            return Err("The saved page contains too many awards.".into());
        }
        let ts = timestamp.ok_or("Save the fully loaded earned list, including its dates.")?;
        let seconds = if ts.is_empty() {
            0
        } else {
            ts.parse::<u64>().map_err(|_| "Invalid unlock timestamp.")?
        };
        let found = link
            .captures(&row[2])
            .ok_or("An earned entry lacks an award title.")?;
        let text = tags.replace_all(&found[1], "");
        let title = unescape(entities, &text);
        let name = title.split_whitespace().collect::<Vec<_>>().join(" ");
        if name.is_empty() || name.chars().count() > 500 || name.chars().any(char::is_control) {
            return Err("Invalid title in saved page.".into());
        }
        result.push(Reference {
            name,
            date: date(seconds, now)?,
            points,
            id: if id.len() <= 32 {
                id.into_owned()
            } else {
                String::new()
            },
        });
    }
    if result.is_empty() {
        return Err(
            "No earned entries. Choose earned JSON or a fully loaded saved HTML page.".into(),
        );
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ITEM: &str = "<li class='earned' data-award-id='7' data-earned='' data-points='5'><div class='award-title'><a>First</a></div></li>";

    #[test]
    fn successive_pages_do_not_share_fields_or_date_validation() {
        let encoded = ITEM
            .replace("First", "<b>Caf&eacute;</b> &amp; &#x2606;")
            .replace("'7'", "'&#56;'")
            .replace("'5'", "'1&#48;'")
            .replace("''", "'1609459200'");
        assert!(parse(&encoded, 1609459199).is_err());
        let page = format!("<!--{ITEM}--><script>{ITEM}</script><style>{ITEM}</style>{encoded}");
        let first = parse(&page, 1609459200).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].name, "Café & ☆");
        assert_eq!(first[0].date, "2021-01-01T00:00:00Z");
        assert_eq!(first[0].id, "8");
        assert_eq!(first[0].points, 10);
        assert!(parse(&ITEM.replace("data-earned=''", ""), 0).is_err());
        let second = parse(ITEM, 0).unwrap();
        assert_eq!(second[0].name, "First");
        assert_eq!(second[0].id, "7");
        assert_eq!(second[0].points, 5);
        assert_eq!(second[0].date, "Offline");
    }

    #[test]
    fn cached_reader_enforces_byte_and_earned_row_limits() {
        let mut page = ITEM.repeat(5000);
        assert_eq!(parse(&page, 0).unwrap().len(), 5000);
        page.push_str(ITEM);
        assert_eq!(
            parse(&page, 0).err().unwrap(),
            "The saved page contains too many awards."
        );
        let mut page = format!("{ITEM}{}", " ".repeat(2 * 1024 * 1024 - ITEM.len()));
        assert_eq!(parse(&page, 0).unwrap().len(), 1);
        page.push(' ');
        assert_eq!(parse(&page, 0).err().unwrap(), "Saved page exceeds 2 MB.");
    }
}

// HTML 4 named character references, as recognized by the original WebUtility.HtmlDecode.
fn named(key: &str) -> Option<char> {
    let code = match key {
        "AElig" => 198,
        "Aacute" => 193,
        "Acirc" => 194,
        "Agrave" => 192,
        "Alpha" => 913,
        "Aring" => 197,
        "Atilde" => 195,
        "Auml" => 196,
        "Beta" => 914,
        "Ccedil" => 199,
        "Chi" => 935,
        "Dagger" => 8225,
        "Delta" => 916,
        "ETH" => 208,
        "Eacute" => 201,
        "Ecirc" => 202,
        "Egrave" => 200,
        "Epsilon" => 917,
        "Eta" => 919,
        "Euml" => 203,
        "Gamma" => 915,
        "Iacute" => 205,
        "Icirc" => 206,
        "Igrave" => 204,
        "Iota" => 921,
        "Iuml" => 207,
        "Kappa" => 922,
        "Lambda" => 923,
        "Mu" => 924,
        "Ntilde" => 209,
        "Nu" => 925,
        "OElig" => 338,
        "Oacute" => 211,
        "Ocirc" => 212,
        "Ograve" => 210,
        "Omega" => 937,
        "Omicron" => 927,
        "Oslash" => 216,
        "Otilde" => 213,
        "Ouml" => 214,
        "Phi" => 934,
        "Pi" => 928,
        "Prime" => 8243,
        "Psi" => 936,
        "Rho" => 929,
        "Scaron" => 352,
        "Sigma" => 931,
        "THORN" => 222,
        "Tau" => 932,
        "Theta" => 920,
        "Uacute" => 218,
        "Ucirc" => 219,
        "Ugrave" => 217,
        "Upsilon" => 933,
        "Uuml" => 220,
        "Xi" => 926,
        "Yacute" => 221,
        "Yuml" => 376,
        "Zeta" => 918,
        "aacute" => 225,
        "acirc" => 226,
        "acute" => 180,
        "aelig" => 230,
        "agrave" => 224,
        "alefsym" => 8501,
        "alpha" => 945,
        "amp" => 38,
        "and" => 8743,
        "ang" => 8736,
        "aring" => 229,
        "asymp" => 8776,
        "atilde" => 227,
        "auml" => 228,
        "bdquo" => 8222,
        "beta" => 946,
        "brvbar" => 166,
        "bull" => 8226,
        "cap" => 8745,
        "ccedil" => 231,
        "cedil" => 184,
        "cent" => 162,
        "chi" => 967,
        "circ" => 710,
        "clubs" => 9827,
        "cong" => 8773,
        "copy" => 169,
        "crarr" => 8629,
        "cup" => 8746,
        "curren" => 164,
        "dArr" => 8659,
        "dagger" => 8224,
        "darr" => 8595,
        "deg" => 176,
        "delta" => 948,
        "diams" => 9830,
        "divide" => 247,
        "eacute" => 233,
        "ecirc" => 234,
        "egrave" => 232,
        "empty" => 8709,
        "emsp" => 8195,
        "ensp" => 8194,
        "epsilon" => 949,
        "equiv" => 8801,
        "eta" => 951,
        "eth" => 240,
        "euml" => 235,
        "euro" => 8364,
        "exist" => 8707,
        "fnof" => 402,
        "forall" => 8704,
        "frac12" => 189,
        "frac14" => 188,
        "frac34" => 190,
        "frasl" => 8260,
        "gamma" => 947,
        "ge" => 8805,
        "gt" => 62,
        "hArr" => 8660,
        "harr" => 8596,
        "hearts" => 9829,
        "hellip" => 8230,
        "iacute" => 237,
        "icirc" => 238,
        "iexcl" => 161,
        "igrave" => 236,
        "image" => 8465,
        "infin" => 8734,
        "int" => 8747,
        "iota" => 953,
        "iquest" => 191,
        "isin" => 8712,
        "iuml" => 239,
        "kappa" => 954,
        "lArr" => 8656,
        "lambda" => 955,
        "lang" => 9001,
        "laquo" => 171,
        "larr" => 8592,
        "lceil" => 8968,
        "ldquo" => 8220,
        "le" => 8804,
        "lfloor" => 8970,
        "lowast" => 8727,
        "loz" => 9674,
        "lrm" => 8206,
        "lsaquo" => 8249,
        "lsquo" => 8216,
        "lt" => 60,
        "macr" => 175,
        "mdash" => 8212,
        "micro" => 181,
        "middot" => 183,
        "minus" => 8722,
        "mu" => 956,
        "nabla" => 8711,
        "nbsp" => 160,
        "ndash" => 8211,
        "ne" => 8800,
        "ni" => 8715,
        "not" => 172,
        "notin" => 8713,
        "nsub" => 8836,
        "ntilde" => 241,
        "nu" => 957,
        "oacute" => 243,
        "ocirc" => 244,
        "oelig" => 339,
        "ograve" => 242,
        "oline" => 8254,
        "omega" => 969,
        "omicron" => 959,
        "oplus" => 8853,
        "or" => 8744,
        "ordf" => 170,
        "ordm" => 186,
        "oslash" => 248,
        "otilde" => 245,
        "otimes" => 8855,
        "ouml" => 246,
        "para" => 182,
        "part" => 8706,
        "permil" => 8240,
        "perp" => 8869,
        "phi" => 966,
        "pi" => 960,
        "piv" => 982,
        "plusmn" => 177,
        "pound" => 163,
        "prime" => 8242,
        "prod" => 8719,
        "prop" => 8733,
        "psi" => 968,
        "quot" => 34,
        "rArr" => 8658,
        "radic" => 8730,
        "rang" => 9002,
        "raquo" => 187,
        "rarr" => 8594,
        "rceil" => 8969,
        "rdquo" => 8221,
        "real" => 8476,
        "reg" => 174,
        "rfloor" => 8971,
        "rho" => 961,
        "rlm" => 8207,
        "rsaquo" => 8250,
        "rsquo" => 8217,
        "sbquo" => 8218,
        "scaron" => 353,
        "sdot" => 8901,
        "sect" => 167,
        "shy" => 173,
        "sigma" => 963,
        "sigmaf" => 962,
        "sim" => 8764,
        "spades" => 9824,
        "sub" => 8834,
        "sube" => 8838,
        "sum" => 8721,
        "sup" => 8835,
        "sup1" => 185,
        "sup2" => 178,
        "sup3" => 179,
        "supe" => 8839,
        "szlig" => 223,
        "tau" => 964,
        "there4" => 8756,
        "theta" => 952,
        "thetasym" => 977,
        "thinsp" => 8201,
        "thorn" => 254,
        "tilde" => 732,
        "times" => 215,
        "trade" => 8482,
        "uArr" => 8657,
        "uacute" => 250,
        "uarr" => 8593,
        "ucirc" => 251,
        "ugrave" => 249,
        "uml" => 168,
        "upsih" => 978,
        "upsilon" => 965,
        "uuml" => 252,
        "weierp" => 8472,
        "xi" => 958,
        "yacute" => 253,
        "yen" => 165,
        "yuml" => 255,
        "zeta" => 950,
        "zwj" => 8205,
        "zwnj" => 8204,
        _ => return None,
    };
    char::from_u32(code)
}
