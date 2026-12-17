import { FormEvent, useEffect, useState } from "react";
import { useNavigate, useSearchParams } from "react-router-dom";
import { useTranslation } from "react-i18next";
import { api, getErrorMessage } from "../../api/client";
import { useAuth } from "../../contexts/AuthContext";
import Turnstile, { useTurnstileToken } from "../../components/Turnstile";
import TermsOfServiceField from "../../components/auth/TermsOfServiceField";
import RegistrationUnavailableNotice from "../../components/auth/RegistrationUnavailableNotice";
import { useSiteMeta } from "../../contexts/SiteMetaContext";
import GoogleButton from "../../components/auth/GoogleButton";
import styles from "../Auth.module.css";

/** 他パネルへ切り替えて戻ってきても再開できるよう、親（`AuthCarouselPage`）に持たせる状態。 */
export interface RegisterPanelState {
  email: string;
  sent: boolean;
  directEmail: string;
  username: string;
  password: string;
  birthday: string;
  agreeTos: boolean;
}

export const REGISTER_PANEL_INITIAL_STATE: RegisterPanelState = {
  email: "",
  sent: false,
  directEmail: "",
  username: "",
  password: "",
  birthday: "",
  agreeTos: false,
};

interface RegisterPanelProps {
  state: RegisterPanelState;
  onChange: (patch: Partial<RegisterPanelState>) => void;
}

/**
 * ログインカルーセル（issue #243）の「サインアップ」パネル本体。外枠（見出し・カード）は
 * 親の`AuthCarouselPage`が持つため、フォームのみを描画する。
 *
 * このパネルは非アクティブ時に実際にアンマウントされる（同じラベル文言を持つ他パネルの
 * フィールドとDOM上で衝突しないよう、アクティブなパネルだけを描画する設計。#243）。
 * そのためメール確認送信済み等の「途中状態」は`state`/`onChange`経由で親に持たせ、
 * 他パネルへ切り替えて戻ってきても続きから再開できるようにしている。
 */
export default function RegisterPanel({ state, onChange }: RegisterPanelProps) {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const { login } = useAuth();
  const { accountLimitReached, registrationClosed } = useSiteMeta();

  // requireEmailVerification フラグ（null = まだロード中）。再マウントのたびに再取得するが
  // `/api/meta`は軽量・冪等なので問題ない。
  const [requireEmailVerification, setRequireEmailVerification] = useState<boolean | null>(null);
  const [turnstileSiteKey, setTurnstileSiteKey] = useState("");
  const turnstile = useTurnstileToken();

  // Google 認証から戻ってきたときの失敗理由（`/api/auth/google/callback` が `google_error` で渡す）。
  const [searchParams] = useSearchParams();
  const googleErrorCode = searchParams.get("google_error");
  const [error, setError] = useState(
    googleErrorCode ? t(`errors:${googleErrorCode}`, { defaultValue: t("errors:UNKNOWN_WITH_CODE", { code: googleErrorCode }) }) : "",
  );
  const [loading, setLoading] = useState(false);

  useEffect(() => {
    api.meta().then((meta) => {
      setRequireEmailVerification(meta.requireEmailVerification ?? false);
      setTurnstileSiteKey(meta.turnstileSiteKey ?? "");
    }).catch(() => {
      // メタ取得失敗時はデフォルト false
      setRequireEmailVerification(false);
    });
  }, []);

  // ─── メール確認フロー ────────────────────────────────────────────

  async function handleVerifySubmit(e: FormEvent) {
    e.preventDefault();
    setError("");
    setLoading(true);
    try {
      await api.auth.requestEmailVerification(state.email, turnstile.token);
      onChange({ sent: true });
    } catch (err) {
      setError(getErrorMessage(err));
      turnstile.reset();
    } finally {
      setLoading(false);
    }
  }

  if (requireEmailVerification === true && state.sent) {
    return (
      <>
        <p style={{ textAlign: "center", color: "#a0aec0", lineHeight: 1.6 }}>
          {t("auth:register.emailSentDescription", { email: state.email })}
        </p>
      </>
    );
  }

  if (registrationClosed || accountLimitReached) {
    return <RegistrationUnavailableNotice />;
  }

  if (requireEmailVerification === true) {
    return (
      <>
        <p style={{ textAlign: "center", color: "#a0aec0", marginBottom: "1rem", fontSize: "0.9rem" }}>
          {t("auth:register.verifyDescription")}
        </p>
        <form onSubmit={handleVerifySubmit} className={styles.form}>
          <label className={styles.label}>
            {t("auth:register.emailLabel")}
            <input
              type="email"
              value={state.email}
              onChange={(e) => onChange({ email: e.target.value })}
              className={styles.input}
              required
              autoFocus
            />
          </label>
          <Turnstile siteKey={turnstileSiteKey} onToken={turnstile.onToken} resetKey={turnstile.resetKey} />
          {error && <p className={styles.error}>{error}</p>}
          <button
            type="submit"
            className={styles.button}
            disabled={loading || (!!turnstileSiteKey && !turnstile.token)}
          >
            {loading ? t("auth:register.sending") : t("auth:register.sendVerificationEmail")}
          </button>
          <GoogleButton purpose="register" disabled={loading} />
        </form>
      </>
    );
  }

  // ─── 直接登録フロー（requireEmailVerification === false） ─────────

  async function handleDirectSubmit(e: FormEvent) {
    e.preventDefault();
    setError("");
    setLoading(true);
    try {
      const res = await api.auth.registerDirect(
        state.directEmail,
        state.username,
        state.password,
        turnstile.token,
        state.birthday,
        state.agreeTos
      );
      login(res.token, res.user);
      navigate("/");
    } catch (err) {
      setError(getErrorMessage(err));
      turnstile.reset();
    } finally {
      setLoading(false);
    }
  }

  // ロード中は空を表示
  if (requireEmailVerification === null) {
    return null;
  }

  return (
    <>
      <form onSubmit={handleDirectSubmit} className={styles.form}>
        <label className={styles.label}>
          {t("auth:register.emailLabel")}
          <input
            type="email"
            value={state.directEmail}
            onChange={(e) => onChange({ directEmail: e.target.value })}
            className={styles.input}
            required
            autoFocus
          />
        </label>
        <label className={styles.label}>
          {t("auth:register.usernameLabel")}
          <input
            type="text"
            value={state.username}
            onChange={(e) => onChange({ username: e.target.value })}
            className={styles.input}
            required
          />
        </label>
        <label className={styles.label}>
          {t("auth:register.passwordLabel")}
          <input
            type="password"
            value={state.password}
            onChange={(e) => onChange({ password: e.target.value })}
            className={styles.input}
            required
          />
        </label>
        <label className={styles.label}>
          {t("auth:register.birthdayLabel")}
          <input
            type="date"
            value={state.birthday}
            onChange={(e) => onChange({ birthday: e.target.value })}
            className={styles.input}
          />
        </label>
        <TermsOfServiceField agreed={state.agreeTos} onChange={(agreeTos) => onChange({ agreeTos })} />
        <Turnstile siteKey={turnstileSiteKey} onToken={turnstile.onToken} resetKey={turnstile.resetKey} />
        {error && <p className={styles.error}>{error}</p>}
        <button type="submit" className={styles.button} disabled={loading || (!!turnstileSiteKey && !turnstile.token)}>
          {loading ? t("auth:register.submitting") : t("auth:register.submit")}
        </button>
        <GoogleButton purpose="register" disabled={loading} />
      </form>
    </>
  );
}
