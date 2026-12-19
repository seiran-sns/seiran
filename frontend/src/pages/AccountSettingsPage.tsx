import { FormEvent, useEffect, useRef, useState } from "react";
import { useSearchParams } from "react-router-dom";
import { useTranslation } from "react-i18next";
import { QRCodeSVG } from "qrcode.react";
import { api, getErrorMessage, type GoogleLinkStatus, type PasskeySummary } from "../api/client";
import type { UserProfile } from "../api/types";
import SettingsShell from "../components/settings/SettingsShell";
import SwitchField from "../components/common/SwitchField";
import { useAuth } from "../contexts/AuthContext";
import panel from "../components/common/Panel.module.css";
import styles from "./AccountSettings.module.css";

/** メインメニュー「設定」内のアカウント設定（#55）。DID確認・パスワード変更・退会（旧プロフィール編集画面から移動）。 */
/** Google 連携の前のスクロール位置を、認証から戻ったときのために置いておく sessionStorage のキー。 */
const GOOGLE_SCROLL_KEY = "seiran.accountSettings.googleScrollY";

export default function AccountSettingsPage() {
  const { t } = useTranslation();
  const { user, logout } = useAuth();

  const [did, setDid] = useState<string | undefined>(undefined);
  const [didStatus, setDidStatus] = useState<UserProfile["did_status"]>(undefined);
  const [loading, setLoading] = useState(true);

  // 二段階認証（TOTP）
  const [totpEnabled, setTotpEnabled] = useState(false);
  const [totpSetup, setTotpSetup] = useState<{ secret: string; otpauth_url: string } | null>(null);
  const [totpCode, setTotpCode] = useState("");
  const [totpPassword, setTotpPassword] = useState("");
  const [recoveryCodes, setRecoveryCodes] = useState<string[]>([]);
  const [totpBusy, setTotpBusy] = useState(false);
  // メールによる二段階認証。無効にするときは現在のパスワードを確認する。
  const [emailTwoFactor, setEmailTwoFactor] = useState(false);
  const [emailAvailable, setEmailAvailable] = useState(true);
  const [emailDisabling, setEmailDisabling] = useState(false);
  const [emailPassword, setEmailPassword] = useState("");
  const [trustedDevices, setTrustedDevices] = useState(0);
  const [totpError, setTotpError] = useState("");
  const [passkeys, setPasskeys] = useState<PasskeySummary[]>([]);
  const [passkeyName, setPasskeyName] = useState("");
  const [passkeyBusy, setPasskeyBusy] = useState(false);
  const [passkeyError, setPasskeyError] = useState("");
  const [google, setGoogle] = useState<GoogleLinkStatus | null>(null);
  const [googleBusy, setGoogleBusy] = useState(false);
  // 紐付けの結果（`/api/auth/google/callback` が `google` / `google_error` で渡す）。
  const [searchParams] = useSearchParams();
  const googleErrorCode = searchParams.get("google_error");
  const [googleMessage, setGoogleMessage] = useState(
    googleErrorCode
      ? t(`errors:${googleErrorCode}`, { defaultValue: t("errors:UNKNOWN_WITH_CODE", { code: googleErrorCode }) })
      : searchParams.get("google") === "linked"
        ? t("account:accountSettings.googleLinkedNotice")
        : "",
  );
  const googleMessageIsError = googleErrorCode !== null;

  // Google 認証から戻ったとき、連携の前の位置までスクロールし直す（結果の表示が画面外になるのを防ぐ）。
  // 他の節（二段階認証・パスキー）が非同期で読み込まれて高さが変わるので、読み込みのたびに合わせ直し、
  // 一定時間たつか利用者が自分でスクロールしたらやめる。
  const restoreScrollY = useRef<number | null>(null);
  useEffect(() => {
    if (searchParams.get("google") === null && searchParams.get("google_error") === null) return;
    let saved: string | null = null;
    try {
      saved = sessionStorage.getItem(GOOGLE_SCROLL_KEY);
      sessionStorage.removeItem(GOOGLE_SCROLL_KEY);
    } catch {
      // sessionStorage が使えないときは復元しない。
    }
    if (saved === null) return;
    restoreScrollY.current = Number(saved);
    const stop = () => {
      restoreScrollY.current = null;
    };
    const timer = window.setTimeout(stop, 3000);
    window.addEventListener("wheel", stop, { once: true });
    window.addEventListener("touchmove", stop, { once: true });
    return () => {
      window.clearTimeout(timer);
      window.removeEventListener("wheel", stop);
      window.removeEventListener("touchmove", stop);
    };
  }, [searchParams]);

  // メールアドレス変更
  const [newEmail, setNewEmail] = useState("");
  const [changingEmail, setChangingEmail] = useState(false);
  const [emailError, setEmailError] = useState("");
  const [emailRequested, setEmailRequested] = useState(false);

  // パスワード変更
  const [currentPassword, setCurrentPassword] = useState("");
  const [newPassword, setNewPassword] = useState("");
  const [newPasswordConfirm, setNewPasswordConfirm] = useState("");
  const [changingPassword, setChangingPassword] = useState(false);
  const [passwordError, setPasswordError] = useState("");
  const [passwordSaved, setPasswordSaved] = useState(false);

  // 全セッションからログアウト（発行済みJWTの一括失効）
  const [revoking, setRevoking] = useState(false);
  const [revokeError, setRevokeError] = useState("");

  // 退会
  const [withdrawHandle, setWithdrawHandle] = useState("");
  const [withdrawing, setWithdrawing] = useState(false);
  const [withdrawError, setWithdrawError] = useState("");
  const [showWithdrawForm, setShowWithdrawForm] = useState(false);

  useEffect(() => {
    if (!user) return;
    let cancelled = false;
    api.users
      .profile(user.username)
      .then((p) => {
        if (cancelled) return;
        setDid(p.at_did);
        setDidStatus(p.did_status);
      })
      .finally(() => !cancelled && setLoading(false));
    api.account.totp.status().then((st) => {
      if (cancelled) return;
      setTotpEnabled(st.enabled);
      setEmailTwoFactor(st.email_enabled);
      setEmailAvailable(st.email_available);
      setTrustedDevices(st.trusted_devices);
    });
    api.account.passkeys.list().then((items) => !cancelled && setPasskeys(items));
    api.account.google.status().then((status) => !cancelled && setGoogle(status)).catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [user]);

  useEffect(() => {
    if (restoreScrollY.current !== null) window.scrollTo(0, restoreScrollY.current);
  }, [google, passkeys, totpEnabled, trustedDevices]);

  async function registerPasskey(e: FormEvent) {
    e.preventDefault();
    setPasskeyBusy(true);
    setPasskeyError("");
    try {
      const item = await api.account.passkeys.register(passkeyName.trim());
      setPasskeys((current) => [...current, item]);
      setPasskeyName("");
    } catch (err) {
      setPasskeyError(getErrorMessage(err));
    } finally {
      setPasskeyBusy(false);
    }
  }

  async function linkGoogle() {
    setGoogleBusy(true);
    setGoogleMessage("");
    try {
      const { url } = await api.account.google.start();
      try {
        sessionStorage.setItem(GOOGLE_SCROLL_KEY, String(window.scrollY));
      } catch {
        // 保存できなくても連携は進める。
      }
      window.location.assign(url);
    } catch (err) {
      setGoogleMessage(getErrorMessage(err));
      setGoogleBusy(false);
    }
  }

  async function unlinkGoogle() {
    if (!confirm(t("account:accountSettings.googleUnlinkConfirm"))) return;
    setGoogleBusy(true);
    setGoogleMessage("");
    try {
      await api.account.google.unlink();
      setGoogle((current) => (current ? { ...current, linked: false, email: null } : current));
    } catch (err) {
      setGoogleMessage(getErrorMessage(err));
    } finally {
      setGoogleBusy(false);
    }
  }

  async function deletePasskey(id: string) {
    if (!confirm(t("account:accountSettings.passkeyDeleteConfirm"))) return;
    setPasskeyError("");
    try {
      await api.account.passkeys.delete(id);
      setPasskeys((current) => current.filter((item) => item.id !== id));
    } catch (err) {
      setPasskeyError(getErrorMessage(err));
    }
  }

  async function toggleEmailTwoFactor(next: boolean) {
    setTotpError("");
    if (!next) {
      // 無効にするときはパスワード確認の欄を出す（確定は confirmDisableEmailTwoFactor）。
      setEmailDisabling(true);
      return;
    }
    setTotpBusy(true);
    try {
      await api.account.totp.setEmail(true);
      setEmailTwoFactor(true);
    } catch (err) {
      setTotpError(getErrorMessage(err));
    } finally {
      setTotpBusy(false);
    }
  }

  async function confirmDisableEmailTwoFactor(e: FormEvent) {
    e.preventDefault();
    setTotpBusy(true);
    setTotpError("");
    try {
      await api.account.totp.setEmail(false, emailPassword);
      setEmailTwoFactor(false);
      setEmailDisabling(false);
      setEmailPassword("");
      setTrustedDevices(0);
    } catch (err) {
      setTotpError(getErrorMessage(err));
    } finally {
      setTotpBusy(false);
    }
  }

  async function revokeTrustedDevices() {
    setTotpError("");
    try {
      await api.account.totp.revokeTrustedDevices();
      setTrustedDevices(0);
    } catch (err) {
      setTotpError(getErrorMessage(err));
    }
  }

  async function startTotpSetup() {
    setTotpBusy(true);
    setTotpError("");
    try {
      setTotpSetup(await api.account.totp.setup());
    } catch (err) {
      setTotpError(getErrorMessage(err));
    } finally {
      setTotpBusy(false);
    }
  }

  async function enableTotp(e: FormEvent) {
    e.preventDefault();
    setTotpBusy(true);
    setTotpError("");
    try {
      const result = await api.account.totp.enable(totpCode.trim());
      setRecoveryCodes(result.recovery_codes);
      setTotpEnabled(true);
      setTotpSetup(null);
      setTotpCode("");
    } catch (err) {
      setTotpError(getErrorMessage(err));
    } finally {
      setTotpBusy(false);
    }
  }

  async function disableTotp(e: FormEvent) {
    e.preventDefault();
    setTotpBusy(true);
    setTotpError("");
    try {
      await api.account.totp.disable(totpPassword);
      setTotpEnabled(false);
      setTotpPassword("");
      setRecoveryCodes([]);
    } catch (err) {
      setTotpError(getErrorMessage(err));
    } finally {
      setTotpBusy(false);
    }
  }

  async function changePassword(e: FormEvent) {
    e.preventDefault();
    setPasswordError("");
    setPasswordSaved(false);
    if (newPassword !== newPasswordConfirm) {
      setPasswordError(t("account:accountSettings.passwordMismatch"));
      return;
    }
    setChangingPassword(true);
    try {
      await api.account.changePassword(currentPassword, newPassword);
      setPasswordSaved(true);
      setCurrentPassword("");
      setNewPassword("");
      setNewPasswordConfirm("");
    } catch (err) {
      setPasswordError(getErrorMessage(err));
    } finally {
      setChangingPassword(false);
    }
  }

  async function requestEmailChange(e: FormEvent) {
    e.preventDefault();
    setEmailError("");
    setEmailRequested(false);
    setChangingEmail(true);
    try {
      await api.account.requestEmailChange(newEmail.trim());
      setEmailRequested(true);
      setNewEmail("");
    } catch (err) {
      setEmailError(getErrorMessage(err));
    } finally {
      setChangingEmail(false);
    }
  }

  async function revokeAllSessions() {
    if (!confirm(t("account:accountSettings.revokeAllSessionsConfirm"))) return;
    setRevoking(true);
    setRevokeError("");
    try {
      await api.account.revokeAllSessions();
      // このリクエスト自身のトークンも失効するため、自分自身もログアウトする
      // （preserveRedirect: falseの理由はLeftNav.tsxのhandleLogout参照）。
      logout({ preserveRedirect: false });
    } catch (err) {
      setRevokeError(getErrorMessage(err));
      setRevoking(false);
    }
  }

  async function withdraw(e: FormEvent) {
    e.preventDefault();
    if (!confirm(t("profile:profileEditPage.withdrawConfirm"))) return;
    setWithdrawing(true);
    setWithdrawError("");
    try {
      await api.account.withdraw(withdrawHandle.trim());
      logout({ preserveRedirect: false });
    } catch (err) {
      setWithdrawError(getErrorMessage(err));
    } finally {
      setWithdrawing(false);
    }
  }

  const center = (
    <>
      {loading ? (
        <p className={panel.message}>{t("common:loading")}</p>
      ) : (
        <div className={styles.section}>
          <h3 className={styles.sectionTitle}>{t("account:accountSettings.identityTitle")}</h3>
          <div className={styles.identityRow}>
            <span className={styles.identityLabel}>{t("account:accountSettings.emailLabel")}</span>
            <span className={styles.identityValue}>{user?.email}</span>
          </div>
          {(did || didStatus) && (
            <div className={styles.identityRow}>
              <span className={styles.identityLabel}>DID</span>
              <span className={styles.identityValue}>
                {did ??
                  (didStatus === "pending_dns"
                    ? t("account:accountSettings.didPendingDns")
                    : t("account:accountSettings.didNone"))}
              </span>
            </div>
          )}
          {!did && didStatus === "pending_dns" && (
            <p className={styles.identityHint}>{t("account:accountSettings.didPendingDnsHint")}</p>
          )}
        </div>
      )}

      <form className={styles.section} onSubmit={requestEmailChange}>
        <h3 className={styles.sectionTitle}>{t("account:accountSettings.emailChangeTitle")}</h3>
        {emailError && <p className={styles.error}>{emailError}</p>}
        {emailRequested && <p className={styles.success}>{t("account:accountSettings.emailChangeRequested")}</p>}
        <label className={styles.label}>
          {t("account:accountSettings.newEmailLabel")}
          <input
            className={styles.input}
            type="email"
            value={newEmail}
            onChange={(e) => setNewEmail(e.target.value)}
            autoComplete="email"
            required
          />
        </label>
        <button className={styles.save} type="submit" disabled={changingEmail || !newEmail.trim()}>
          {changingEmail ? t("common:saving") : t("account:accountSettings.changeEmailButton")}
        </button>
      </form>

      <form className={styles.section} onSubmit={changePassword}>
        <h3 className={styles.sectionTitle}>{t("account:accountSettings.passwordTitle")}</h3>
        {passwordError && <p className={styles.error}>{passwordError}</p>}
        {passwordSaved && <p className={styles.success}>{t("account:accountSettings.passwordSaved")}</p>}
        <label className={styles.label}>
          {t("account:accountSettings.currentPasswordLabel")}
          <input
            className={styles.input}
            type="password"
            value={currentPassword}
            onChange={(e) => setCurrentPassword(e.target.value)}
            autoComplete="current-password"
            required
          />
        </label>
        <label className={styles.label}>
          {t("account:accountSettings.newPasswordLabel")}
          <input
            className={styles.input}
            type="password"
            value={newPassword}
            onChange={(e) => setNewPassword(e.target.value)}
            autoComplete="new-password"
            minLength={8}
            required
          />
        </label>
        <label className={styles.label}>
          {t("account:accountSettings.newPasswordConfirmLabel")}
          <input
            className={styles.input}
            type="password"
            value={newPasswordConfirm}
            onChange={(e) => setNewPasswordConfirm(e.target.value)}
            autoComplete="new-password"
            minLength={8}
            required
          />
        </label>
        <button className={styles.save} type="submit" disabled={changingPassword}>
          {changingPassword ? t("common:saving") : t("account:accountSettings.changePasswordButton")}
        </button>
      </form>

      <section className={styles.section}>
        <h3 className={styles.sectionTitle}>{t("account:accountSettings.revokeAllSessionsTitle")}</h3>
        <p>{t("account:accountSettings.revokeAllSessionsDescription")}</p>
        {revokeError && <p className={styles.error}>{revokeError}</p>}
        <button
          className={styles.save}
          type="button"
          onClick={revokeAllSessions}
          disabled={revoking}
        >
          {revoking ? t("common:saving") : t("account:accountSettings.revokeAllSessionsButton")}
        </button>
      </section>

      <section className={styles.section}>
        <h3 className={styles.sectionTitle}>{t("account:accountSettings.totpTitle")}</h3>
        <SwitchField
          checked={emailTwoFactor || emailDisabling}
          onChange={toggleEmailTwoFactor}
          disabled={totpBusy || (!emailAvailable && !emailTwoFactor)}
        >
          {t("account:accountSettings.emailTwoFactorLabel")}
        </SwitchField>
        <p>{t(emailAvailable ? "account:accountSettings.emailTwoFactorDescription" : "account:accountSettings.emailTwoFactorUnavailable")}</p>
        {emailDisabling && (
          <form onSubmit={confirmDisableEmailTwoFactor}>
            <label className={styles.label}>
              {t("account:accountSettings.currentPasswordLabel")}
              <input className={styles.input} type="password" value={emailPassword} onChange={(e) => setEmailPassword(e.target.value)} autoComplete="current-password" required />
            </label>
            <button className={styles.dangerBtn} type="submit" disabled={totpBusy}>
              {t("account:accountSettings.emailTwoFactorDisableButton")}
            </button>{" "}
            <button type="button" onClick={() => { setEmailDisabling(false); setEmailPassword(""); }}>
              {t("common:cancel")}
            </button>
          </form>
        )}
        <p>{t(totpEnabled ? "account:accountSettings.totpEnabled" : "account:accountSettings.totpDisabled")}</p>
        {totpError && <p className={styles.error}>{totpError}</p>}
        {recoveryCodes.length > 0 && (
          <div>
            <p className={styles.success}>{t("account:accountSettings.recoveryCodesNotice")}</p>
            <pre className={styles.recoveryCodes}>{recoveryCodes.join("\n")}</pre>
          </div>
        )}
        {!totpEnabled && !totpSetup && recoveryCodes.length === 0 && (
          <button className={styles.save} type="button" onClick={startTotpSetup} disabled={totpBusy}>
            {t("account:accountSettings.totpSetupButton")}
          </button>
        )}
        {totpSetup && (
          <form onSubmit={enableTotp}>
            <p>{t("account:accountSettings.totpScanHint")}</p>
            <div className={styles.qrCode}><QRCodeSVG value={totpSetup.otpauth_url} size={192} /></div>
            <p className={styles.secret}>{totpSetup.secret}</p>
            <label className={styles.label}>
              {t("account:accountSettings.totpCodeLabel")}
              <input className={styles.input} value={totpCode} onChange={(e) => setTotpCode(e.target.value)} inputMode="numeric" autoComplete="one-time-code" required />
            </label>
            <button className={styles.save} type="submit" disabled={totpBusy || totpCode.trim().length !== 6}>
              {t("account:accountSettings.totpEnableButton")}
            </button>
          </form>
        )}
        {totpEnabled && recoveryCodes.length === 0 && (
          <form onSubmit={disableTotp}>
            <label className={styles.label}>
              {t("account:accountSettings.currentPasswordLabel")}
              <input className={styles.input} type="password" value={totpPassword} onChange={(e) => setTotpPassword(e.target.value)} autoComplete="current-password" required />
            </label>
            <button className={styles.dangerBtn} type="submit" disabled={totpBusy}>
              {t("account:accountSettings.totpDisableButton")}
            </button>
          </form>
        )}
        {trustedDevices > 0 && (
          <div>
            <p>{t("account:accountSettings.trustedDevicesDescription", { count: trustedDevices })}</p>
            <button className={styles.dangerBtn} type="button" onClick={revokeTrustedDevices}>
              {t("account:accountSettings.trustedDevicesRevokeButton")}
            </button>
          </div>
        )}
      </section>

      <section className={styles.section}>
        <h3 className={styles.sectionTitle}>{t("account:accountSettings.passkeyTitle")}</h3>
        <p>{t("account:accountSettings.passkeyDescription")}</p>
        {passkeyError && <p className={styles.error}>{passkeyError}</p>}
        {passkeys.length === 0 ? (
          <p>{t("account:accountSettings.passkeyEmpty")}</p>
        ) : (
          <ul className={styles.passkeyList}>
            {passkeys.map((item) => (
              <li key={item.id}>
                <span>{item.name}</span>
                <button className={styles.ghost} type="button" onClick={() => deletePasskey(item.id)}>
                  {t("account:accountSettings.passkeyDeleteButton")}
                </button>
              </li>
            ))}
          </ul>
        )}
        <form onSubmit={registerPasskey}>
          <label className={styles.label}>
            {t("account:accountSettings.passkeyNameLabel")}
            <input className={styles.input} value={passkeyName} onChange={(e) => setPasskeyName(e.target.value)} maxLength={100} required />
          </label>
          <button className={styles.save} type="submit" disabled={passkeyBusy || !passkeyName.trim() || !window.PublicKeyCredential}>
            {passkeyBusy ? t("common:saving") : t("account:accountSettings.passkeyAddButton")}
          </button>
        </form>
      </section>

      {google?.enabled && (
        <section className={styles.section}>
          <h3 className={styles.sectionTitle}>{t("account:accountSettings.googleTitle")}</h3>
          {googleMessage && (
            <p className={googleMessageIsError ? styles.error : undefined} role="status">{googleMessage}</p>
          )}
          {google.linked ? (
            <>
              <p>{t("account:accountSettings.googleLinked", { email: google.email ?? "" })}</p>
              <button className={styles.ghost} type="button" onClick={unlinkGoogle} disabled={googleBusy}>
                {t("account:accountSettings.googleUnlink")}
              </button>
            </>
          ) : (
            <>
              <p>{t("account:accountSettings.googleNotLinked")}</p>
              <button className={styles.save} type="button" onClick={linkGoogle} disabled={googleBusy}>
                {t("account:accountSettings.googleLink")}
              </button>
            </>
          )}
        </section>
      )}

      {/* 退会（#29、旧プロフィール編集画面からこちらへ移動、#55） */}
      <div className={styles.dangerZone}>
        <h3 className={styles.dangerTitle}>{t("profile:profileEditPage.dangerZoneTitle")}</h3>
        {!showWithdrawForm ? (
          <button className={styles.dangerBtn} onClick={() => setShowWithdrawForm(true)}>
            {t("profile:profileEditPage.withdrawButton")}
          </button>
        ) : (
          <form className={styles.withdrawForm} onSubmit={withdraw}>
            <p className={styles.dangerHint}>
              {t("profile:profileEditPage.withdrawHint.body")}
              {t("profile:profileEditPage.withdrawHint.handlePrefix")}
              <strong>@{user?.username}</strong>
              {t("profile:profileEditPage.withdrawHint.handleSuffix")}
            </p>
            {withdrawError && <p className={styles.error}>{withdrawError}</p>}
            <input
              className={styles.input}
              value={withdrawHandle}
              onChange={(e) => setWithdrawHandle(e.target.value)}
              placeholder={user?.username ?? ""}
              disabled={withdrawing}
            />
            <div className={styles.withdrawActions}>
              <button
                type="button"
                className={styles.ghost}
                onClick={() => {
                  setShowWithdrawForm(false);
                  setWithdrawError("");
                }}
                disabled={withdrawing}
              >
                {t("common:cancel")}
              </button>
              <button type="submit" className={styles.dangerBtn} disabled={withdrawing || !withdrawHandle.trim()}>
                {withdrawing ? t("profile:profileEditPage.withdrawing") : t("profile:profileEditPage.withdrawSubmit")}
              </button>
            </div>
          </form>
        )}
      </div>
    </>
  );

  return <SettingsShell center={center} />;
}
