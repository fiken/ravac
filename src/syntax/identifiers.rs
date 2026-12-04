const TABLE: &[u8] = include_bytes!("identifiers.bin");

const fn kind(cp: usize) -> u8 {
    let page = TABLE[cp >> 8] as usize;
    let bits = TABLE[0x1100 + page * 64 + (cp & 255) / 4];
    (bits >> ((cp & 3) * 2)) & 3
}

const ASCII: [u8; 128] = {
    let mut table = [0; 128];
    let mut i = 0;
    while i < table.len() {
        table[i] = kind(i);
        i += 1;
    }
    table
};

pub(super) fn part(ch: char) -> bool {
    kind(ch as usize) != 0
}

pub(super) fn start(ch: char) -> bool {
    if ch.is_ascii() {
        ASCII[ch as usize] == 2
    } else {
        kind(ch as usize) == 2
    }
}

pub(super) fn scan<'a>(
    tail: &'a str,
    names: &'a elsa::sync::FrozenVec<Box<str>>,
) -> (usize, &'a str) {
    let bytes = tail.as_bytes();
    let mut at = 0;
    let mut copied = 0;
    let mut name = String::new();
    while let Some(&b) = bytes.get(at) {
        let (category, len) = if b.is_ascii() {
            (ASCII[b as usize], 1)
        } else {
            let ch = tail[at..].chars().next().unwrap();
            (kind(ch as usize), ch.len_utf8())
        };
        match category {
            0 => break,
            3 => {
                name.push_str(&tail[copied..at]);
                copied = at + len;
            }
            _ => {}
        }
        at += len;
    }
    if copied == 0 {
        (at, &tail[..at])
    } else {
        name.push_str(&tail[copied..at]);
        (at, names.push_get(name.into_boxed_str()))
    }
}
