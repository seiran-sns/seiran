//! 自分の投稿の編集で、本文だけが変わったことの検証と、Bluesky のレコードへの反映。
//!
//! Bluesky の AppView は、facet の中身（リンク先・メンション先・タグ）や並び順が変わった編集を
//! まるごと却下する。編集後の本文からメンションを解決し直すと、解決の成否が投稿時と変わっただけで
//! 却下されるので、投稿時のレコードの facet をそのまま使い、位置だけを新しい本文に合わせる。

use std::ops::Range;

use serde_json::Value as JsonValue;

use crate::mention::{scan_hashtag, scan_mention, scan_url};

/// CW 付きの投稿は、Bluesky に流す本文（警告文）が編集しても変わらない。レコードが同一だと CID が
/// 変わらず、編集を知らせる `update` も流れないので、警告文の末尾にこの不可視文字を足す。
pub const CW_EDIT_MARK: char = '\u{200B}';

/// 本文中のリンク・メンション・ハッシュタグの範囲（バイト位置）を順に返す。Markdown 形式の
/// リンク（`[表示](URL)`）は全体で1つと数える。
fn element_ranges(text: &str) -> Vec<Range<usize>> {
    let chars: Vec<char> = text.chars().collect();
    let offsets: Vec<usize> = text
        .char_indices()
        .map(|(at, _)| at)
        .chain([text.len()])
        .collect();
    let mut ranges = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let end = match chars[i] {
            '[' => scan_markdown_link(&chars, i),
            'h' => scan_url(&chars, i),
            '#' => scan_hashtag(&chars, i).map(|(_, end)| end),
            '@' => scan_mention(&chars, i).map(|(_, end)| end),
            _ => None,
        };
        match end {
            Some(end) => {
                ranges.push(offsets[i]..offsets[end]);
                i = end;
            }
            None => i += 1,
        }
    }
    ranges
}

fn scan_markdown_link(chars: &[char], start: usize) -> Option<usize> {
    let label_end = start
        + chars[start..]
            .iter()
            .position(|c| matches!(c, ']' | '\n'))?;
    if chars.get(label_end) != Some(&']') || chars.get(label_end + 1) != Some(&'(') {
        return None;
    }
    let url_end = scan_url(chars, label_end + 2)?;
    (chars.get(url_end) == Some(&')')).then_some(url_end + 1)
}

/// リンク・メンション・ハッシュタグが、数も中身も順番も同じか。
pub fn has_same_elements(old: &str, new: &str) -> bool {
    let old_elements = element_ranges(old).into_iter().map(|r| &old[r]);
    old_elements.eq(element_ranges(new).into_iter().map(|r| &new[r]))
}

/// 本文の要素1つと、レコードの`text`でそれに当たる範囲。
struct AlignedElement {
    body: Range<usize>,
    text: Range<usize>,
    /// この範囲に付いている facet。
    facets: Vec<JsonValue>,
}

/// facet の範囲。`text`の文字境界に合わないものは`None`。
fn facet_range(text: &str, facet: &JsonValue) -> Option<Range<usize>> {
    let at = |key: &str| usize::try_from(facet["index"][key].as_u64()?).ok();
    let range = at("byteStart")?..at("byteEnd")?;
    text.get(range.clone()).filter(|s| !s.is_empty())?;
    Some(range)
}

fn move_facet(facet: &JsonValue, from: usize, to: usize) -> Option<JsonValue> {
    let mut moved = facet.clone();
    for key in ["byteStart", "byteEnd"] {
        let at = usize::try_from(facet["index"][key].as_u64()?).ok()?;
        moved["index"][key] = (at.checked_sub(from)? + to).into();
    }
    Some(moved)
}

/// 本文と、それを変換したレコードの`text`を、要素ごとに対応づける。要素以外の地の文が一致しない・
/// どの要素にも属さない facet があるなど、対応づけられなければ`None`。
fn align(body: &str, text: &str, facets: &[JsonValue]) -> Option<Vec<AlignedElement>> {
    let ranges: Vec<Range<usize>> = facets
        .iter()
        .map(|f| facet_range(text, f))
        .collect::<Option<_>>()?;
    let text_elements = element_ranges(text);
    let mut aligned = Vec::new();
    let mut claimed = 0;
    let (mut body_at, mut text_at) = (0, 0);
    for element in element_ranges(body) {
        let plain = &body[body_at..element.start];
        text.get(text_at..)?.strip_prefix(plain)?;
        let start = text_at + plain.len();
        let same_as_body = text[start..].starts_with(&body[element.clone()]);
        let end = if let Some(facet) = ranges.iter().find(|r| r.start == start) {
            facet.end
        } else if let Some(converted) = text_elements.iter().find(|r| r.start == start) {
            // facet が無くても表記だけ変換されていることがある（DID が分からないメンション）。
            converted.end
        } else if same_as_body {
            start + element.len()
        } else {
            return None;
        };
        let inside: Vec<JsonValue> = facets
            .iter()
            .zip(&ranges)
            .filter(|(_, r)| r.start >= start && r.end <= end)
            .map(|(f, _)| f.clone())
            .collect();
        claimed += inside.len();
        aligned.push(AlignedElement {
            body: element.clone(),
            text: start..end,
            facets: inside,
        });
        (body_at, text_at) = (element.end, end);
    }
    (body[body_at..] == *text.get(text_at..)? && claimed == facets.len()).then_some(aligned)
}

/// レコードの`text`と`facets`。
fn record_text(record: &JsonValue) -> (&str, &[JsonValue]) {
    (
        record["text"].as_str().unwrap_or_default(),
        record["facets"].as_array().map_or(&[], Vec::as_slice),
    )
}

fn with_text(record: &JsonValue, text: String, facets: Vec<JsonValue>) -> JsonValue {
    let mut edited = record.clone();
    edited["text"] = text.into();
    if !facets.is_empty() {
        edited["facets"] = facets.into();
    }
    edited
}

/// 投稿のレコードを、編集後の本文に合わせて書き換える。変わるのは`text`と facet の位置だけ。
/// 本文とレコードを対応づけられない・要素が変わっているなら`None`。
pub fn edited_record(record: &JsonValue, old_body: &str, new_body: &str) -> Option<JsonValue> {
    let (old_text, old_facets) = record_text(record);
    let elements = align(old_body, old_text, old_facets)?;
    if !has_same_elements(old_body, new_body) {
        return None;
    }
    let mut text = String::new();
    // facet の並び順も変えられないので、元の配列での位置に戻す。
    let mut facets: Vec<(usize, JsonValue)> = Vec::new();
    let mut body_at = 0;
    for (element, new_range) in elements.iter().zip(element_ranges(new_body)) {
        text.push_str(&new_body[body_at..new_range.start]);
        for facet in &element.facets {
            let position = old_facets.iter().position(|f| f == facet)?;
            facets.push((position, move_facet(facet, element.text.start, text.len())?));
        }
        text.push_str(&old_text[element.text.clone()]);
        body_at = new_range.end;
    }
    text.push_str(&new_body[body_at..]);
    facets.sort_by_key(|(position, _)| *position);
    let facets = facets.into_iter().map(|(_, f)| f).collect();
    Some(with_text(record, text, facets))
}

/// CW 付きの投稿のレコードを、編集されたと分かるように書き換える（[`CW_EDIT_MARK`]）。
pub fn edited_cw_record(record: &JsonValue) -> JsonValue {
    let (text, facets) = record_text(record);
    with_text(record, format!("{text}{CW_EDIT_MARK}"), facets.to_vec())
}

/// 外部の ATP クライアントが書き換えた`text`と`facets`から、編集後の本文を組み立てる。facet の
/// 付いた要素は、投稿時の本文での表記に戻す。要素が変わっていれば`None`。
pub fn body_from_edited_record(
    record: &JsonValue,
    old_body: &str,
    edited: &JsonValue,
) -> Option<String> {
    let (old_text, old_facets) = record_text(record);
    let (new_text, new_facets) = record_text(edited);
    if old_facets.len() != new_facets.len() {
        return None;
    }
    let mut body = String::new();
    let mut text_at = 0;
    for element in align(old_body, old_text, old_facets)? {
        let Some(facet) = element.facets.first() else {
            continue;
        };
        let position = old_facets.iter().position(|f| f == facet)?;
        let offset = facet_range(old_text, facet)?.start - element.text.start;
        let start = facet_range(new_text, &new_facets[position])?
            .start
            .checked_sub(offset)?;
        let shown = &old_text[element.text.clone()];
        new_text.get(start..)?.strip_prefix(shown)?;
        body.push_str(new_text.get(text_at..start)?);
        body.push_str(&old_body[element.body.clone()]);
        text_at = start + shown.len();
    }
    body.push_str(new_text.get(text_at..)?);
    // 書き換え後のレコードと一致すれば、facet の中身・並び・位置も含めて本文だけの編集と言える。
    let expected = edited_record(record, old_body, &body)?;
    (record_text(&expected) == (new_text, new_facets)).then_some(body)
}

/// 他 seiran の投稿のレコードが、投稿後に編集されたものに見えるか。`original_body`は
/// `seiranPost.body`（編集しても投稿時のまま残る）。
pub fn record_looks_edited(record: &JsonValue, original_body: &str, has_cw: bool) -> bool {
    let (text, facets) = record_text(record);
    if has_cw {
        text.ends_with(CW_EDIT_MARK)
    } else {
        align(original_body, text, facets).is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facet(text: &str, part: &str, feature: JsonValue) -> JsonValue {
        let start = text.find(part).unwrap();
        serde_json::json!({
            "index": {"byteStart": start, "byteEnd": start + part.len()},
            "features": [feature],
        })
    }

    fn mention(text: &str, part: &str) -> JsonValue {
        facet(text, part, serde_json::json!({"did": "did:plc:a"}))
    }

    fn link(text: &str, part: &str) -> JsonValue {
        facet(
            text,
            part,
            serde_json::json!({"uri": "https://a.example/long"}),
        )
    }

    fn record(text: &str, facets: Vec<JsonValue>) -> JsonValue {
        serde_json::json!({
            "text": text, "facets": facets, "seiranPost": {"body": "元"}, "createdAt": "t",
        })
    }

    #[test]
    fn elements_must_be_the_same_in_the_same_order() {
        let old = "@alice こんにちは https://a.example #tag";
        for (new, same) in [
            ("@alice さようなら https://a.example です #tag", true),
            ("こんにちは https://a.example #tag", false),
            ("@alice https://a.example/x #tag", false),
            ("@alice #tag https://a.example", false),
            ("@alice こんにちは https://a.example #tag #more", false),
            ("@alice こんにちは https://a.example #tagx", false),
            ("mail@x.example @alice https://a.example #tag", true),
        ] {
            assert_eq!(has_same_elements(old, new), same, "{new}");
        }
        assert!(!has_same_elements(
            "[表示](https://a.example)",
            "[別の表示](https://a.example)"
        ));
    }

    #[test]
    fn edited_record_changes_only_text_and_facet_positions() {
        let old = "@alice.local.test やあ https://a.example";
        // 並び順が位置の順でない facet も、元の順番のまま残す。
        let record = record(
            old,
            vec![
                link(old, "https://a.example"),
                mention(old, "@alice.local.test"),
            ],
        );
        let edited = edited_record(
            &record,
            "@alice やあ https://a.example",
            "おーい @alice 元気？ https://a.example !",
        )
        .unwrap();
        let text = "おーい @alice.local.test 元気？ https://a.example !";
        assert_eq!(edited["text"], text);
        assert_eq!(
            edited["facets"],
            serde_json::json!([
                link(text, "https://a.example"),
                mention(text, "@alice.local.test")
            ])
        );
        assert_eq!(edited["seiranPost"], record["seiranPost"]);
        assert!(edited_record(&record, "@alice やあ https://a.example", "やあ").is_none());
        assert!(edited_record(&record, "違う本文", "やあ").is_none());
    }

    #[test]
    fn shortened_link_of_external_client_is_kept() {
        let old = "見て a.example/lo... だよ";
        let record = record(old, vec![link(old, "a.example/lo...")]);
        let body = "見て [a.example/lo...](https://a.example/long) だよ";
        let edited = edited_record(
            &record,
            body,
            "ほら [a.example/lo...](https://a.example/long)",
        )
        .unwrap();
        assert_eq!(edited["text"], "ほら a.example/lo...");
        assert_eq!(
            edited["facets"][0],
            link("ほら a.example/lo...", "a.example/lo...")
        );
    }

    #[test]
    fn markdown_link_written_in_seiran_keeps_its_inner_facet() {
        let old = "[表示](https://a.example) だよ";
        let record = record(old, vec![link(old, "https://a.example")]);
        let edited = edited_record(&record, old, "ほら [表示](https://a.example)").unwrap();
        let text = "ほら [表示](https://a.example)";
        assert_eq!(edited["text"], text);
        assert_eq!(edited["facets"][0], link(text, "https://a.example"));
    }

    #[test]
    fn record_without_facets_stays_without_them() {
        let record = serde_json::json!({"text": "元"});
        let edited = edited_record(&record, "元", "後").unwrap();
        assert_eq!(edited, serde_json::json!({"text": "後"}));
    }

    #[test]
    fn body_is_restored_from_externally_edited_record() {
        let old = "@alice.local.test やあ";
        let new = "やあ、@alice.local.test 元気？";
        let before = record(old, vec![mention(old, "@alice.local.test")]);
        let body = |after: &JsonValue| body_from_edited_record(&before, "@alice やあ", after);
        let after = record(new, vec![mention(new, "@alice.local.test")]);
        assert_eq!(body(&after).as_deref(), Some("やあ、@alice 元気？"));

        assert_eq!(body(&record(new, vec![])), None, "メンションの削除");
        assert_eq!(
            body(&record(new, vec![link(new, "@alice.local.test")])),
            None,
            "facet の中身の変更"
        );
        let tagged = "やあ、@alice.local.test #tag";
        assert_eq!(
            body(&record(tagged, vec![mention(tagged, "@alice.local.test")])),
            None,
            "タグの追加"
        );
    }

    #[test]
    fn edited_records_of_other_seiran_are_detected() {
        let text = "@alice.other.test やあ";
        let original = record(text, vec![mention(text, "@alice.other.test")]);
        assert!(!record_looks_edited(
            &original,
            "@alice@other.test やあ",
            false
        ));
        let edited = edited_record(
            &original,
            "@alice@other.test やあ",
            "@alice@other.test ども",
        );
        assert!(record_looks_edited(
            &edited.unwrap(),
            "@alice@other.test やあ",
            false
        ));

        let warned = record("注意", vec![]);
        assert!(!record_looks_edited(&warned, "本文", true));
        assert!(record_looks_edited(
            &edited_cw_record(&warned),
            "本文",
            true
        ));
    }
}
