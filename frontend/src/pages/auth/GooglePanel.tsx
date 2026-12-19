import { useState } from "react";
import { useSearchParams } from "react-router-dom";
import { useTranslation } from "react-i18next";
import GoogleButton from "../../components/auth/GoogleButton";
import styles from "../Auth.module.css";

/**
 * ログインカルーセルの「Googleでサインアップ」パネル。メール確認の要否に関わらず、Google 認証へ進む
 * ボタンだけを置く。ユーザー名・生年月日・利用規約への同意は、認証後の `/register/google` で聞く。
 */
export default function GooglePanel() {
  const { t } = useTranslation();
  // Google 認証から戻ってきたときの失敗理由（`/api/auth/google/callback` が `google_error` で渡す）。
  const [searchParams] = useSearchParams();
  const code = searchParams.get("google_error");
  const [error] = useState(
    code ? t(`errors:${code}`, { defaultValue: t("errors:UNKNOWN_WITH_CODE", { code }) }) : "",
  );

  return (
    <div className={styles.form}>
      <p style={{ color: "#a0aec0", fontSize: "0.9rem", margin: 0 }}>{t("auth:google.description")}</p>
      {error && <p className={styles.error}>{error}</p>}
      <GoogleButton purpose="register" />
    </div>
  );
}
