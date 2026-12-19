import { FormEvent, useEffect, useRef, useState } from "react";
import { Link, useLocation, useNavigate, useSearchParams } from "react-router-dom";
import { useTranslation } from "react-i18next";
import { api, getErrorMessage, isMigrationResume, isTotpRequired } from "../../api/client";
import type { TotpRequiredResponse } from "../../api/types";
import { useAuth } from "../../contexts/AuthContext";
import { storeMigrationRequest } from "../migrationStorage";
import { useToast } from "../../contexts/ToastContext";
import GoogleButton from "../../components/auth/GoogleButton";
import styles from "../Auth.module.css";

/**
 * ログインカルーセル（issue #243）の「ログイン」パネル本体。外枠（見出し・カード）は
 * 親の`AuthCarouselPage`が持つため、フォームのみを描画する。
 *
 * `/forgot-password`も`panelFromPath`上は「ログイン」パネルとして扱われる（専用タブを
 * 持たず、ログインパネルの中身がパスワードリセット申請フォームに差し替わる形）。
 * ログインパネルはこの2ルート間で常にマウントされたままなので、パスワード
 * リセット申請の入力途中状態もこのコンポーネント自身のstateで問題ない。
 */
export default function LoginPanel() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const location = useLocation();
  const [searchParams] = useSearchParams();
  const { login } = useAuth();
  const { showInfo } = useToast();
  const [identifier, setIdentifier] = useState("");
  const [password, setPassword] = useState("");
  // Google 認証から戻ってきたときの失敗理由（`/api/auth/google/callback` が `google_error` で渡す）。
  const googleErrorCode = searchParams.get("google_error");
  const [error, setError] = useState(
    googleErrorCode ? t(`errors:${googleErrorCode}`, { defaultValue: t("errors:UNKNOWN_WITH_CODE", { code: googleErrorCode }) }) : "",
  );
  const [loading, setLoading] = useState(false);
  // 二段階認証が有効なユーザーの場合、パスワード検証後にこのstateへ切り替わり
  // 二段階目（コード入力）を表示する。
  const [pending, setPending] = useState<TotpRequiredResponse | null>(null);
  const pendingToken = pending?.pending_token ?? null;
  const [rememberDevice, setRememberDevice] = useState(false);
  const [emailResent, setEmailResent] = useState(false);
  const [totpCode, setTotpCode] = useState("");
  const [totpError, setTotpError] = useState("");
  const [totpLoading, setTotpLoading] = useState(false);
  const [disableEmailSent, setDisableEmailSent] = useState(false);

  // パスワードリセット申請（旧`/forgot-password`ページ）
  const [fpEmail, setFpEmail] = useState("");
  const [fpSent, setFpSent] = useState(false);
  const [fpError, setFpError] = useState("");
  const [fpLoading, setFpLoading] = useState(false);

  function finishLogin(res: { token: string; user: Parameters<typeof login>[1] }) {
    login(res.token, res.user);
    const redirectTo = searchParams.get("redirect");
    navigate(redirectTo && redirectTo.startsWith("/") ? redirectTo : "/");
  }

  // Google 認証でログインできたあとの戻り（コールバックが渡す一回限りのチケットを、通常のログインと
  // 同じ応答に引き換える）。StrictMode の二重実行で2回引き換えない（2回目は消費済みで失敗する）。
  const googleTicket = searchParams.get("google_ticket");
  const googleNotice = searchParams.get("google_notice");
  const googleStarted = useRef(false);
  useEffect(() => {
    if (!googleTicket || googleStarted.current) return;
    googleStarted.current = true;
    setLoading(true);
    api.auth.google
      .finishLogin(googleTicket)
      .then((res) => {
        // 登録のつもりで、すでに連携済みの Google アカウントを使ったとき（ログインとして扱われた）。
        if (googleNotice === "ALREADY_LINKED") showInfo(t("auth:login.googleAlreadyLinked"));
        finishLogin(res);
      })
      .catch((err) => {
        setError(getErrorMessage(err));
        setLoading(false);
      });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [googleTicket]);

  async function handleSubmit(e: FormEvent) {
    e.preventDefault();
    setError("");
    setLoading(true);
    try {
      const res = await api.auth.login(identifier, password);
      if (isTotpRequired(res)) {
        setPending(res);
        setEmailResent(false);
        setRememberDevice(false);
      } else if (isMigrationResume(res)) {
        // 希望したユーザー名と転入用のパスワードで入った、途中の DID 転入。転入画面で続きから進める。
        storeMigrationRequest({
          id: res.migration_resume.request_id,
          token: res.migration_resume.request_token,
        });
        navigate("/register/migrate");
      } else {
        finishLogin(res);
      }
    } catch (err) {
      setError(getErrorMessage(err) || t("auth:login.genericError"));
    } finally {
      setLoading(false);
    }
  }

  async function handlePasskeyLogin() {
    setError("");
    setLoading(true);
    try {
      finishLogin(await api.auth.loginWithPasskey());
    } catch (err) {
      setError(getErrorMessage(err) || t("auth:login.genericError"));
    } finally {
      setLoading(false);
    }
  }

  async function handleTotpSubmit(e: FormEvent) {
    e.preventDefault();
    if (!pendingToken) return;
    setTotpError("");
    setTotpLoading(true);
    try {
      const res = await api.auth.totp.verify(pendingToken, totpCode, rememberDevice);
      finishLogin(res);
    } catch (err) {
      setTotpError(getErrorMessage(err) || t("auth:totpVerify.invalidCode"));
    } finally {
      setTotpLoading(false);
    }
  }

  async function handleResendEmail() {
    if (!pendingToken) return;
    setTotpError("");
    try {
      await api.auth.totp.resendEmailCode(pendingToken);
      setEmailResent(true);
    } catch (err) {
      setTotpError(getErrorMessage(err) || t("auth:login.genericError"));
    }
  }

  async function handleLostAccess() {
    if (!pendingToken) return;
    try {
      await api.auth.totp.requestDisableEmail(pendingToken);
      setDisableEmailSent(true);
    } catch (err) {
      setTotpError(getErrorMessage(err) || t("auth:login.genericError"));
    }
  }

  async function handleForgotSubmit(e: FormEvent) {
    e.preventDefault();
    setFpError("");
    setFpLoading(true);
    try {
      await api.auth.requestPasswordReset(fpEmail);
      setFpSent(true);
    } catch (err) {
      setFpError(getErrorMessage(err));
    } finally {
      setFpLoading(false);
    }
  }

  if (location.pathname.startsWith("/forgot-password")) {
    if (fpSent) {
      return (
        <>
          <p style={{ textAlign: "center", color: "#a0aec0", fontSize: "0.9rem", margin: "0 0 24px" }}>
            {t("auth:forgotPassword.sentDescription")}
          </p>
          <p className={styles.link}>
            <Link to="/login">{t("auth:forgotPassword.backToLoginLink")}</Link>
          </p>
        </>
      );
    }
    return (
      <>
        <p className={styles.description}>{t("auth:forgotPassword.description")}</p>
        <form onSubmit={handleForgotSubmit} className={styles.form}>
          <label className={styles.label}>
            {t("auth:forgotPassword.emailLabel")}
            <input
              type="email"
              value={fpEmail}
              onChange={(e) => setFpEmail(e.target.value)}
              className={styles.input}
              required
              autoFocus
            />
          </label>
          {fpError && <p className={styles.error}>{fpError}</p>}
          <button type="submit" className={styles.button} disabled={fpLoading}>
            {fpLoading ? t("auth:forgotPassword.sending") : t("auth:forgotPassword.submit")}
          </button>
        </form>
        <p className={styles.link}>
          <Link to="/login">{t("auth:forgotPassword.backToLoginLink")}</Link>
        </p>
      </>
    );
  }

  if (pending) {
    const descriptionKey = pending.totp && pending.email ? "descriptionBoth" : pending.email ? "descriptionEmail" : "description";
    return (
      <>
        <h3 className={styles.subtitle}>{t("auth:totpVerify.title")}</h3>
        <p>{t(`auth:totpVerify.${descriptionKey}`)}</p>
        {pending.email && (pending.email_code_sent || emailResent) && <p>{t("auth:totpVerify.emailSent")}</p>}
        <form onSubmit={handleTotpSubmit} className={styles.form}>
          <label className={styles.label}>
            {t("auth:totpVerify.codeLabel")}
            <input
              type="text"
              value={totpCode}
              onChange={(e) => setTotpCode(e.target.value)}
              className={styles.input}
              placeholder={t("auth:totpVerify.codePlaceholder") ?? undefined}
              autoComplete="one-time-code"
              required
              autoFocus
            />
          </label>
          <label>
            <input type="checkbox" checked={rememberDevice} onChange={(e) => setRememberDevice(e.target.checked)} />{" "}
            {t("auth:totpVerify.rememberDevice")}
          </label>
          {totpError && <p className={styles.error}>{totpError}</p>}
          <button type="submit" className={styles.button} disabled={totpLoading}>
            {totpLoading ? t("auth:totpVerify.submitting") : t("auth:totpVerify.submit")}
          </button>
        </form>
        {pending.email && (
          <p className={styles.link}>
            <button type="button" className={styles.linkButton} onClick={handleResendEmail}>
              {t("auth:totpVerify.resendEmail")}
            </button>
          </p>
        )}
        {disableEmailSent ? (
          <p className={styles.link}>{t("auth:totpVerify.disableEmailSent")}</p>
        ) : (
          <p className={styles.link}>
            <button type="button" className={styles.linkButton} onClick={handleLostAccess}>
              {t("auth:totpVerify.lostAccessLink")}
            </button>
          </p>
        )}
        <p className={styles.link}>
          <button type="button" className={styles.linkButton} onClick={() => setPending(null)}>
            {t("auth:totpVerify.backToLoginLink")}
          </button>
        </p>
      </>
    );
  }

  return (
    <>
      <form onSubmit={handleSubmit} className={styles.form}>
        <label className={styles.label}>
          {t("auth:login.identifierLabel")}
          <input
            type="text"
            value={identifier}
            onChange={(e) => setIdentifier(e.target.value)}
            className={styles.input}
            required
            autoFocus
          />
        </label>
        <label className={styles.label}>
          {t("auth:login.passwordLabel")}
          <input
            type="password"
            value={password}
            onChange={(e) => setPassword(e.target.value)}
            className={styles.input}
            required
          />
        </label>
        {error && <p className={styles.error}>{error}</p>}
        <button type="submit" className={styles.button} disabled={loading}>
          {loading ? t("auth:login.submitting") : t("auth:login.submit")}
        </button>
        <button type="button" className={styles.button} disabled={loading || !window.PublicKeyCredential} onClick={handlePasskeyLogin}>
          {t("auth:login.passkeySubmit")}
        </button>
        <GoogleButton purpose="login" disabled={loading} />
      </form>
      <p className={styles.link}>
        {t("auth:login.forgotPasswordPrefix")} <Link to="/forgot-password">{t("auth:login.forgotPasswordLink")}</Link>
      </p>
    </>
  );
}
