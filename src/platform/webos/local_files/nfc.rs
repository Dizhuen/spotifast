use super::nfc_tables::{compose_pair, decompose_pair, singleton_decomposition};

// ============================================================================
// 3. UTF-8, Full NFC Normalization (CCC + Hangul + Greek + Vietnamese + Kana)
// ============================================================================

// Unicode Hangul Jamo algorithmic composition constants (Unicode Standard §3.12).
const HANGUL_S_BASE: u32 = 0xAC00;
const HANGUL_L_BASE: u32 = 0x1100;
const HANGUL_L_COUNT: u32 = 19;
const HANGUL_V_BASE: u32 = 0x1161;
const HANGUL_V_COUNT: u32 = 21;
const HANGUL_T_BASE: u32 = 0x11A7;
const HANGUL_T_COUNT: u32 = 28;
const HANGUL_N_COUNT: u32 = HANGUL_V_COUNT * HANGUL_T_COUNT; // 588
const HANGUL_S_COUNT: u32 = HANGUL_L_COUNT * HANGUL_N_COUNT; // 11172

/// Canonical Combining Class (CCC) for combining marks across Latin,
/// Cyrillic, Greek, Hebrew, Arabic, Thai, and Japanese Kana.
const fn combining_class(c: char) -> u8 {
    match c {
        // Japanese Kana Voiced / Semi-voiced sound marks
        '\u{3099}' | '\u{309A}' => 8,
        // Thai Phinthu
        '\u{0E3A}' => 9,
        // Hebrew points (Sheva .. Rafe, Shin/Sin dots)
        '\u{05B0}' => 10,
        '\u{05B1}' => 11,
        '\u{05B2}' => 12,
        '\u{05B3}' => 13,
        '\u{05B4}' => 14,
        '\u{05B5}' => 15,
        '\u{05B6}' => 16,
        '\u{05B7}' => 17,
        '\u{05B8}' | '\u{05C7}' => 18,
        '\u{05B9}'..='\u{05BA}' => 19,
        '\u{05BB}' => 20,
        '\u{05BC}' => 21,
        '\u{05BD}' => 22,
        '\u{05BF}' => 23,
        '\u{05C1}' => 24,
        '\u{05C2}' => 25,
        // Arabic tashkeel (Fathatan .. Sukun, Superscript Alef)
        '\u{064B}' => 27,
        '\u{064C}' => 28,
        '\u{064D}' => 29,
        '\u{064E}' => 30,
        '\u{064F}' => 31,
        '\u{0650}' => 32,
        '\u{0651}' => 33,
        '\u{0652}' => 34,
        '\u{0670}' => 35,
        // Thai vowels below & tone marks
        '\u{0E38}'..='\u{0E39}' => 103,
        '\u{0E48}'..='\u{0E4B}' => 107,
        // Overlays (Combining Diacritical Marks)
        '\u{0334}'..='\u{0338}' => 1,
        // Attached below (Palatalized/Retroflex hook, Cedilla, Ogonek)
        '\u{0321}'..='\u{0322}' | '\u{0327}'..='\u{0328}' => 202,
        // Attached top-right (Horn for Vietnamese ơ / ư)
        '\u{031B}' => 216,
        // Below marks (Latin/Greek/Hebrew/Arabic)
        '\u{0316}'..='\u{0319}'
        | '\u{031C}'..='\u{0320}'
        | '\u{0323}'..='\u{0326}'
        | '\u{0329}'..='\u{0333}'
        | '\u{0339}'..='\u{033C}'
        | '\u{0347}'..='\u{0349}'
        | '\u{034D}'..='\u{034E}'
        | '\u{0353}'..='\u{0356}'
        | '\u{0359}'..='\u{035A}'
        | '\u{0591}'
        | '\u{0596}'
        | '\u{059B}'
        | '\u{05A2}'..='\u{05A7}'
        | '\u{05AA}'
        | '\u{05C5}'
        | '\u{0655}'..='\u{0656}'
        | '\u{065C}'
        | '\u{06E3}'
        | '\u{06EA}'
        | '\u{06ED}' => 220,
        // Hebrew below-right / left marks
        '\u{059A}' | '\u{05AD}' => 222,
        '\u{05AE}' => 228,
        // Above marks (Latin, Greek, Cyrillic, Hebrew, Arabic)
        '\u{0300}'..='\u{0314}'
        | '\u{033D}'..='\u{0344}'
        | '\u{0346}'
        | '\u{034A}'..='\u{034C}'
        | '\u{0350}'..='\u{0352}'
        | '\u{0357}'
        | '\u{035B}'
        | '\u{0363}'..='\u{036F}'
        | '\u{0483}'..='\u{0487}'
        | '\u{0592}'..='\u{0595}'
        | '\u{0597}'..='\u{0599}'
        | '\u{059C}'..='\u{05A1}'
        | '\u{05A8}'..='\u{05A9}'
        | '\u{05AB}'..='\u{05AC}'
        | '\u{05AF}'
        | '\u{05C4}'
        | '\u{0610}'..='\u{061A}'
        | '\u{0653}'..='\u{0654}'
        | '\u{0657}'..='\u{065B}'
        | '\u{065D}'..='\u{065F}'
        | '\u{06D6}'..='\u{06DC}'
        | '\u{06DF}'..='\u{06E2}'
        | '\u{06E4}'
        | '\u{06E7}'..='\u{06E8}'
        | '\u{06EB}'..='\u{06EC}' => 230,
        // Above-right marks
        '\u{0315}' | '\u{031A}' | '\u{0358}' => 232,
        // Double below / double above marks
        '\u{035C}' | '\u{035F}' | '\u{0362}' => 233,
        '\u{035D}'..='\u{035E}' | '\u{0360}'..='\u{0361}' => 234,
        // Greek ypogegrammeni
        '\u{0345}' => 240,
        _ => 0,
    }
}

/// Composes Unicode NFD sequences into canonical NFC form with:
/// - Unicode Canonical Ordering (CCC reordering) for multi-mark sequences
///   (Vietnamese `ệ`/`ấ`/`ữ`, Pinyin `ǚ`, multi-diacritic Latin).
/// - Algorithmic Korean Hangul Jamo composition (`L + V [+ T] -> Syllable`).
/// - Canonical composition for Latin-1, Latin Extended-A/B/Additional,
///   Vietnamese, Pinyin, Cyrillic, Greek, and Japanese Hiragana/Katakana.
///
/// Recursively pushes the canonical NFD decomposition of `c` into `out`.
fn push_nfd(c: char, out: &mut Vec<char>) {
    let cp = c as u32;
    // Hangul algorithmic decomposition (Unicode Standard §3.12).
    if (HANGUL_S_BASE..HANGUL_S_BASE + HANGUL_S_COUNT).contains(&cp) {
        let s_idx = cp - HANGUL_S_BASE;
        let l = HANGUL_L_BASE + s_idx / HANGUL_N_COUNT;
        let v = HANGUL_V_BASE + (s_idx % HANGUL_N_COUNT) / HANGUL_T_COUNT;
        let t_idx = s_idx % HANGUL_T_COUNT;
        if let Some(ch) = char::from_u32(l) {
            out.push(ch);
        }
        if let Some(ch) = char::from_u32(v) {
            out.push(ch);
        }
        if t_idx > 0
            && let Some(ch) = char::from_u32(HANGUL_T_BASE + t_idx)
        {
            out.push(ch);
        }
        return;
    }
    if let Some(single) = singleton_decomposition(c) {
        push_nfd(single, out);
        return;
    }
    if let Some((base, mark)) = decompose_pair(c) {
        push_nfd(base, out);
        out.push(mark);
        return;
    }
    out.push(c);
}

pub fn normalize_nfc(input: &str) -> String {
    if input.is_ascii() {
        return input.to_owned();
    }
    let mut chars = Vec::with_capacity(input.len());
    for c in input.chars() {
        push_nfd(c, &mut chars);
    }
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < chars.len() {
        let mut starter = chars[i];
        i += 1;

        // Hangul Jamo algorithmic composition: L + V (+ optional T), or LV + T.
        if let Some((composed, consumed)) = try_compose_hangul(starter, &chars[i..]) {
            starter = composed;
            i += consumed;
        }

        // Gather all following non-zero CCC combining marks for this starter.
        let mark_start = i;
        while i < chars.len() && combining_class(chars[i]) != 0 {
            i += 1;
        }
        if mark_start == i {
            out.push(starter);
            continue;
        }

        // Canonical Ordering Algorithm: stable sort combining marks by CCC.
        let mut marks: Vec<char> = chars[mark_start..i].to_vec();
        marks.sort_by_key(|&c| combining_class(c));

        // Canonical Composition Algorithm: compose unblocked marks with starter.
        let mut remaining = Vec::new();
        let mut last_ccc: u8 = 0;
        for mark in marks {
            let cur_ccc = combining_class(mark);
            let unblocked = last_ccc == 0 || last_ccc < cur_ccc;
            if unblocked && let Some(composed) = compose_pair(starter, mark) {
                starter = composed;
            } else {
                remaining.push(mark);
                last_ccc = cur_ccc;
            }
        }

        out.push(starter);
        for mark in remaining {
            out.push(mark);
        }
    }

    out
}

/// Composes Hangul Jamo `L + V (+ T)` or `LV + T` per Unicode Standard §3.12.
fn try_compose_hangul(first: char, rest: &[char]) -> Option<(char, usize)> {
    let cp = first as u32;
    // Case 1: Leading consonant L + Vowel V (+ optional Trailing consonant T).
    if (HANGUL_L_BASE..HANGUL_L_BASE + HANGUL_L_COUNT).contains(&cp) {
        let next = *rest.first()? as u32;
        if (HANGUL_V_BASE..HANGUL_V_BASE + HANGUL_V_COUNT).contains(&next) {
            let l_idx = cp - HANGUL_L_BASE;
            let v_idx = next - HANGUL_V_BASE;
            let mut s = HANGUL_S_BASE + (l_idx * HANGUL_V_COUNT + v_idx) * HANGUL_T_COUNT;
            let mut consumed = 1;
            if let Some(&third) = rest.get(1) {
                let t_cp = third as u32;
                if (HANGUL_T_BASE + 1..HANGUL_T_BASE + HANGUL_T_COUNT).contains(&t_cp) {
                    s += t_cp - HANGUL_T_BASE;
                    consumed = 2;
                }
            }
            return char::from_u32(s).map(|ch| (ch, consumed));
        }
    }
    // Case 2: Precomposed LV syllable + Trailing consonant T.
    if (HANGUL_S_BASE..HANGUL_S_BASE + HANGUL_S_COUNT).contains(&cp)
        && (cp - HANGUL_S_BASE).is_multiple_of(HANGUL_T_COUNT)
    {
        let next = *rest.first()? as u32;
        if (HANGUL_T_BASE + 1..HANGUL_T_BASE + HANGUL_T_COUNT).contains(&next) {
            let s = cp + (next - HANGUL_T_BASE);
            return char::from_u32(s).map(|ch| (ch, 1));
        }
    }
    None
}
