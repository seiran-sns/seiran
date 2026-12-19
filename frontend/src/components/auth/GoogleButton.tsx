import { useState } from "react";
import { useTranslation } from "react-i18next";
import { api, getErrorMessage } from "../../api/client";
import { useSiteMeta } from "../../contexts/SiteMetaContext";
import styles from "../../pages/Auth.module.css";

interface GoogleButtonProps {
  purpose: "login" | "register";
  disabled?: boolean;
}

/**
 * 「Googleでログイン」「Googleで登録」ボタン。管理者が Google 認証を設定していないインスタンスでは
 * 何も描画しない。押すと Google の認可画面へ遷移し、結果は `/api/auth/google/callback` が
 * ログイン・登録の続き（`/login/google`・`/register/google`）や元の画面へ戻す。
 */
export default function GoogleButton({ purpose, disabled }: GoogleButtonProps) {
  const { t } = useTranslation();
  const { googleLoginEnabled } = useSiteMeta();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  if (!googleLoginEnabled) return null;

  async function handleClick() {
    setError("");
    setBusy(true);
    try {
      const { url } = await api.auth.google.start(purpose);
      window.location.assign(url);
    } catch (err) {
      setError(getErrorMessage(err));
      setBusy(false);
    }
  }

  return (
    <>
      <button type="button" className={styles.button} disabled={busy || disabled} onClick={handleClick}>
        {purpose === "login" ? t("auth:login.googleSubmit") : t("auth:register.googleSubmit")}
      </button>
      {error && <p className={styles.error}>{error}</p>}
    </>
  );
}
