import { FormEvent, useEffect, useState } from "react";
import { Link, useNavigate, useSearchParams } from "react-router-dom";
import { useTranslation } from "react-i18next";
import { api, getErrorMessage } from "../api/client";
import { useAuth } from "../contexts/AuthContext";
import TermsOfServiceField from "../components/auth/TermsOfServiceField";
import styles from "./Auth.module.css";

/**
 * Google 認証で確認できたあとの新規登録の続き（`/register/google?ticket=...`）。メール
 * アドレスは Google で確認済みなので、ユーザー名（と任意の生年月日・利用規約への同意）だけ決める。
 */
export default function GoogleRegister() {
  const { t } = useTranslation();
  const [searchParams] = useSearchParams();
  const navigate = useNavigate();
  const { login } = useAuth();
  const ticket = searchParams.get("ticket") ?? "";

  // null = 確認中、"" = チケットが無効（期限切れ）。
  const [email, setEmail] = useState<string | null>(null);
  const [username, setUsername] = useState("");
  const [birthday, setBirthday] = useState("");
  const [agreeTos, setAgreeTos] = useState(false);
  const [error, setError] = useState("");
  const [submitting, setSubmitting] = useState(false);

  useEffect(() => {
    if (!ticket) {
      setEmail("");
      return;
    }
    api.auth.google
      .registerTicket(ticket)
      .then((res) => setEmail(res.email))
      .catch(() => setEmail(""));
  }, [ticket]);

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
      <div className={styles.container}>
        <div className={styles.card}>
          <h1 className={styles.title}>{t("common:appName")}</h1>
          <p className={styles.error} style={{ textAlign: "center" }}>{t("auth:googleRegister.expired")}</p>
          <p className={styles.link} style={{ marginTop: "1rem" }}>
            <Link to="/register">{t("auth:verifyEmail.startOverLink")}</Link>
          </p>
        </div>
      </div>
    );
  }

  return (
    <div className={styles.container}>
      <div className={styles.card}>
        <h1 className={styles.title}>{t("common:appName")}</h1>
        <h2 className={styles.subtitle}>{t("auth:googleRegister.title")}</h2>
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
      </div>
    </div>
  );
}
