//! メールアドレスの衝突判定に使う正規化。
//!
//! 外部プロバイダ（Google）のメールアドレスとユーザーのメールアドレスが「同じ人の同じ
//! アドレス」かを判定するときだけ使う。大文字小文字を区別せず、Gmail の別ドメイン表記
//! （`googlemail.com`）を `gmail.com` に揃える。ドットや `+tag` は吸収しない（通常の
//! メール登録側がそれらを別アドレスとして扱うため、揃えないと整合しない）。

const GMAIL: &str = "gmail.com";
const GOOGLEMAIL: &str = "googlemail.com";

/// 衝突判定用に正規化する（前後の空白除去・小文字化・`googlemail.com`→`gmail.com`）。
pub fn normalize(email: &str) -> String {
    let lower = email.trim().to_lowercase();
    match lower.rsplit_once('@') {
        Some((local, GOOGLEMAIL)) => format!("{local}@{GMAIL}"),
        _ => lower,
    }
}

/// 正規化済みアドレスと同じと見なす、`users.email` に保存されうる表記の一覧。
/// `users.email` は登録時の表記のまま（小文字）で持つため、Gmail だけは2つの表記を探す。
pub fn stored_variants(normalized: &str) -> Vec<String> {
    match normalized.rsplit_once('@') {
        Some((local, GMAIL)) => vec![normalized.to_string(), format!("{local}@{GOOGLEMAIL}")],
        _ => vec![normalized.to_string()],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lowercases_and_trims() {
        assert_eq!(normalize("  Foo.Bar@Example.COM "), "foo.bar@example.com");
    }

    #[test]
    fn googlemail_is_gmail() {
        assert_eq!(normalize("a@googlemail.com"), "a@gmail.com");
        assert_eq!(normalize("A@GoogleMail.com"), "a@gmail.com");
    }

    #[test]
    fn dots_and_plus_tags_are_kept() {
        assert_eq!(normalize("a.b+c@gmail.com"), "a.b+c@gmail.com");
    }

    #[test]
    fn only_the_domain_part_is_rewritten() {
        assert_eq!(
            normalize("googlemail.com@example.com"),
            "googlemail.com@example.com"
        );
    }

    #[test]
    fn gmail_has_two_stored_variants() {
        assert_eq!(
            stored_variants("a@gmail.com"),
            vec!["a@gmail.com".to_string(), "a@googlemail.com".to_string()]
        );
        assert_eq!(
            stored_variants("a@example.com"),
            vec!["a@example.com".to_string()]
        );
    }
}
