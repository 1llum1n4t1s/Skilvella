//! 曖昧一致。完全な部分一致で当たらない語にだけ使う。入力はどれも小文字化済み。
//! 画面の即時絞り込み（`static/app.js`）も同じ規則を持つため、変えるときは両方を直す。

fn compact(text: &str) -> Vec<char> {
    text.chars().filter(|c| c.is_alphanumeric()).collect()
}

/// 区切り記号（空白・`-`・`_` など）の有無を無視した一致。英数字の語は単語の先頭からだけ照合し、
/// 単語の境目をまたぐ偶然の一致（`api` と `data-pipeline`）を避ける。
pub(super) fn joined(word: &str, text: &str) -> bool {
    let word = compact(word);
    if word.len() < 3 {
        return false;
    }
    let anywhere = !word.iter().all(char::is_ascii);
    let mut boundary = true;
    text.char_indices().any(|(at, c)| {
        let start = anywhere || boundary;
        boundary = !c.is_alphanumeric();
        start
            && c.is_alphanumeric()
            && text[at..]
                .chars()
                .filter(|c| c.is_alphanumeric())
                .take(word.len())
                .eq(word.iter().copied())
    })
}

/// 説明・タグ・カテゴリは語が多く偶然当たるため、5文字以上の語に限る。
pub(super) fn joined_long(word: &str, text: &str) -> bool {
    compact(word).len() >= 5 && joined(word, text)
}

/// 打ち間違いの許容。5〜8文字は1字、9文字以上は2字まで（隣り合う2字の入れ替えは1字）。
/// 英数字の語は単語の先頭から、それ以外（日本語など）は文中のどこからでも照合する。
pub(super) fn typo(word: &str, text: &str) -> bool {
    let word = compact(word);
    let allowed = match word.len() {
        0..=4 => return false,
        5..=8 => 1,
        _ => 2,
    };
    if word.iter().all(char::is_ascii) {
        text.split(|c: char| !c.is_alphanumeric())
            .any(|token| within(&word, token.chars(), allowed, false))
            // 複数の単語にまたがる語（chromeextension など）。
            || within(&word, compact(text).into_iter(), allowed, false)
    } else {
        within(&word, text.chars(), allowed, true)
    }
}

/// `text` の先頭（`anywhere` なら任意の位置）から始まる部分との編集距離が `allowed` 以下か。
fn within(word: &[char], text: impl Iterator<Item = char>, allowed: usize, anywhere: bool) -> bool {
    let mut before: Vec<usize> = Vec::new();
    let mut column: Vec<usize> = (0..=word.len()).collect();
    let mut previous = None;
    for (index, c) in text.enumerate() {
        let mut next = Vec::with_capacity(column.len());
        next.push(if anywhere { 0 } else { index + 1 });
        for i in 1..=word.len() {
            let mut cost = (column[i - 1] + usize::from(word[i - 1] != c))
                .min(column[i] + 1)
                .min(next[i - 1] + 1);
            if i > 1 && previous == Some(word[i - 1]) && word[i - 2] == c && !before.is_empty() {
                cost = cost.min(before[i - 2] + 1);
            }
            next.push(cost);
        }
        if next[word.len()] <= allowed {
            return true;
        }
        before = std::mem::replace(&mut column, next);
        previous = Some(c);
    }
    false
}

/// 略記（`chrext` → `chrome-extensions`）。単語の先頭から順に文字を拾い、
/// 語の2倍の長さ以内に収まるときだけ一致とする。
pub(super) fn abbreviation(word: &str, name: &str) -> bool {
    let word: Vec<char> = word.chars().collect();
    if word.len() < 3 || !word.iter().all(char::is_ascii_alphanumeric) {
        return false;
    }
    let name: Vec<char> = name.chars().collect();
    (0..name.len())
        .filter(|&i| name[i] == word[0] && (i == 0 || !name[i - 1].is_alphanumeric()))
        .any(|start| {
            let mut rest = name[start..].iter().take(word.len() * 2);
            word.iter().all(|w| rest.any(|c| c == w))
        })
}
