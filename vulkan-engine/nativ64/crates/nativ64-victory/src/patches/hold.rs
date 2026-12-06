//! `VICTORY_IMAGE_HOLD`: words of the title's data held at given values while it runs, as a
//! trainer does, so that runs compared against each other see the same scene (VIctory-NVIDIA PR
//! #1155, mstrmoos: by day the card was ~71% busy, by night 91-95%, and frame times differed by
//! 30-60%). The offsets and values are the user's own: nothing of the title's is here.
//!
//! `VICTORY_IMAGE_HOLD=hour=1234:4=12,minute=1238:4=0`: a name, the offset in the image
//! (hexadecimal), the bytes (1, 2, 4 or 8), `=` and the value (decimal, or hexadecimal with
//! `0x`). The loader writes each ten times a second from a thread of its own, once the title
//! runs, and refuses a place outside the image's writable data.

use nativ64::image_patch::Hold;

/// The holds `text` names, and the entries that are not one.
pub fn parse(text: &str) -> (Vec<Hold>, Vec<String>) {
    let (mut holds, mut bad) = (Vec::new(), Vec::new());
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        match one(part) {
            Some(h) => holds.push(h),
            None => bad.push(part.to_string()),
        }
    }
    (holds, bad)
}

fn one(part: &str) -> Option<Hold> {
    let (word, value) = part.rsplit_once('=')?;
    let (name, place) = word.split_once('=')?;
    let (offset, bytes) = place.trim().split_once(':')?;
    let rva = u32::from_str_radix(offset.trim().trim_start_matches("0x"), 16).ok()?;
    let bytes: usize = bytes.trim().parse().ok().filter(|b| [1, 2, 4, 8].contains(b))?;
    let value = value.trim();
    let value = match value.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16).ok()?,
        None => value.parse().ok()?,
    };
    if bytes < 8 && value >> (bytes * 8) != 0 {
        return None;
    }
    Some(Hold { name: name.trim().to_string(), rva, value: value.to_le_bytes()[..bytes].to_vec() })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Upstream's test, with a value too big for its word refused too.
    #[test]
    fn held_words_are_read() {
        let (all, bad) = parse("hour=10:4=12, minute = 14:1=0x2a,bad=1:4,odd=3:3=1,big=8:1=300");
        assert_eq!(all.len(), 2);
        assert_eq!((all[0].name.as_str(), all[0].rva, all[0].value.as_slice()), ("hour", 0x10, &[12, 0, 0, 0][..]));
        assert_eq!((all[1].name.as_str(), all[1].rva, all[1].value.as_slice()), ("minute", 0x14, &[42][..]));
        assert_eq!(bad, ["bad=1:4", "odd=3:3=1", "big=8:1=300"]);
    }
}
