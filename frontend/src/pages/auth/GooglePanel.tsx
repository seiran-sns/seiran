import { FormEvent, useEffect, useState } from "react";
import { useNavigate, useSearchParams } from "react-router-dom";
import { useTranslation } from "react-i18next";
import { api, getErrorMessage } from "../../api/client";
import { useAuth } from "../../contexts/AuthContext";
import GoogleButton from "../../components/auth/GoogleButton";
import TermsOfServiceField from "../../components/auth/TermsOfServiceField";
import styles from "../Auth.module.css";

/**
 * ログインカルーセルの「Googleでサインアップ」パネル。メール確認の要否に関わらず、最初は
 * Google 認証へ進むボタンだけを置く。認証から戻ると（`?ticket=`）、確認済みのメールアドレスを
 * 示してユーザー名（と任意の生年月日・利用規約への同意）を決めさせる。
 */
export default function GooglePanel() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const { login } = useAuth();
  const [searchParams] = useSearchParams();
  const ticket = searchParams.get("ticket") ?? "";
  const googleErrorCode = searchParams.get("google_error");

  // null = 確認中（チケット無しのときは使わない）、"" = チケットが無効（期限切れ）。
  const [email, setEmail] = useState<string | null>(ticket ? null : "");
  const [username, setUsername] = useState("");
  const [birthday, setBirthday] = useState("");
  const [agreeTos, setAgreeTos] = useState(false);
  const [error, setError] = useState(
    googleErrorCode ? t(`errors:${googleErrorCode}`, { defaultValue: t("errors:UNKNOWN_WITH_CODE", { code: googleErrorCode }) }) : "",
  );
  const [submitting, setSubmitting] = useState(false);

  useEffect(() => {
    if (!ticket) return;
    api.auth.google
      .registerTicket(ticket)
      .then((res) => setEmail(res.email))
      .catch(() => {
        setEmail("");
        setError(t("auth:googleRegister.expired"));
      });
  }, [ticket, t]);

  async function handleSubmit(e: FormEvent) {
    e.preventDefault();
    setError("");
    setSubmitting(true);
    try {
      const res = await api.auth.google.register(ticket, username, birthday, agreeTos);
      login(res.token, res.user);
      navigate("/");
    } catch (err) {
      setError(getErrorMessage(err));
    } finally {
      setSubmitting(false);
    }
  }

  if (email === null) return null;

  if (email === "") {
    return (
      <div className={styles.form}>
        {error && <p className={styles.error}>{error}</p>}
        <GoogleButton purpose="register" />
      </div>
    );
  }

  return (
    <>
      <p style={{ textAlign: "center", color: "#a0aec0", marginBottom: "1rem", fontSize: "0.9rem" }}>
        {t("auth:googleRegister.description", { email })}
      </p>
      <form onSubmit={handleSubmit} className={styles.form}>
        <label className={styles.label}>
          {t("auth:register.usernameLabel")}
          <input
            type="text"
            value={username}
            onChange={(e) => setUsername(e.target.value)}
            className={styles.input}
            required
            autoFocus
            pattern="[a-zA-Z0-9]([a-zA-Z0-9\-]*[a-zA-Z0-9])?"
            maxLength={63}
            title={t("auth:verifyEmail.usernamePatternTitle")}
          />
        </label>
        <label className={styles.label}>
          {t("auth:register.birthdayLabel")}
          <input type="date" value={birthday} onChange={(e) => setBirthday(e.target.value)} className={styles.input} />
        </label>
        <TermsOfServiceField agreed={agreeTos} onChange={setAgreeTos} />
        {error && <p className={styles.error}>{error}</p>}
        <button type="submit" className={styles.button} disabled={submitting}>
          {submitting ? t("auth:register.submitting") : t("auth:register.submit")}
        </button>
      </form>
    </>
  );
}
