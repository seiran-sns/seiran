import { mailLanguage, request } from "./core";
import { getTrustedDeviceToken, setTrustedDeviceToken } from "../lib/trustedDevice";
import type {
  AtprotoOAuthRequestInfo,
  AtprotoOAuthSession,
  AuthResponse,
  LoginResult,
  SetupStatus,
  User,
  VerifyEmailResponse,
  VerifyTokenResponse,
} from "./types";
import { authenticationOptions, credentialJson } from "./webauthn";
import type { AuthenticationOptionsJson, WebAuthnEnvelope } from "./webauthn";

export const setup = {
  status(signal?: AbortSignal) {
    return request<SetupStatus>("GET", "/setup/status", undefined, signal);
  },
  initialize(
    username: string,
    email: string,
    password: string,
    domainCandidate: string | null,
  ) {
    return request<AuthResponse>("POST", "/setup", {
      username,
      email,
      password,
      domain_candidate: domainCandidate,
    });
  },
};

export const auth = {
  requestEmailVerification(email: string, turnstileToken?: string) {
    return request<VerifyEmailResponse>("POST", "/auth/verify-email", {
      email,
      turnstile_token: turnstileToken,
      language: mailLanguage(),
    });
  },
  verifyEmailToken(token: string, signal?: AbortSignal) {
    return request<VerifyTokenResponse>(
      "GET",
      `/auth/verify-token?token=${encodeURIComponent(token)}`,
      undefined,
      signal,
    );
  },
  register(
    username: string,
    password: string,
    registrationToken: string,
    turnstileToken?: string,
    birthday?: string,
    agreeTos?: boolean,
  ) {
    return request<AuthResponse>("POST", "/auth/register", {
      username,
      password,
      registration_token: registrationToken,
      turnstile_token: turnstileToken,
      birthday: birthday || undefined,
      agree_tos: agreeTos,
    });
  },
  registerDirect(
    email: string,
    username: string,
    password: string,
    turnstileToken?: string,
    birthday?: string,
    agreeTos?: boolean,
  ) {
    return request<AuthResponse>("POST", "/auth/register", {
      username,
      password,
      email,
      turnstile_token: turnstileToken,
      birthday: birthday || undefined,
      agree_tos: agreeTos,
    });
  },
  login(identifier: string, password: string) {
    return request<LoginResult>("POST", "/auth/login", {
      identifier,
      password,
      language: mailLanguage(),
      device_token: getTrustedDeviceToken(),
    });
  },
  async loginWithPasskey() {
    const start = await request<WebAuthnEnvelope<AuthenticationOptionsJson>>(
      "POST",
      "/auth/passkeys/start",
    );
    const credential = (await navigator.credentials.get({
      publicKey: authenticationOptions(start.public_key.publicKey),
    })) as PublicKeyCredential | null;
    if (!credential) throw new Error("Passkey authentication was cancelled");
    return request<AuthResponse>("POST", "/auth/passkeys/finish", {
      token: start.token,
      credential: credentialJson(credential),
    });
  },
  google: {
    /** Google の認可画面の URL を取得する（呼び出し側が遷移する）。 */
    start(purpose: "login" | "register") {
      return request<{ url: string }>("POST", "/auth/google/start", { purpose });
    },
    /** コールバックで受け取ったチケットを、通常のログインと同じ応答に引き換える。 */
    finishLogin(ticket: string) {
      return request<AuthResponse>("POST", "/auth/google/login", { ticket });
    },
    registerTicket(ticket: string) {
      return request<{ email: string }>(
        "GET",
        `/auth/google/register-ticket?ticket=${encodeURIComponent(ticket)}`,
      );
    },
    register(ticket: string, username: string, birthday?: string, agreeTos?: boolean) {
      return request<AuthResponse>("POST", "/auth/google/register", {
        ticket,
        username,
        birthday: birthday || undefined,
        agree_tos: agreeTos,
      });
    },
  },
  me() {
    // /auth/me は AuthContext がリトライ結果を見て認証失効を判断する。
    // ここでグローバル401ハンドラを発火すると、一時的な401でも確認前に
    // トークンを破棄してしまうため通知を抑止する（#108）。
    return request<User>("GET", "/auth/me", undefined, undefined, false);
  },
  requestPasswordReset(email: string) {
    return request<{ message: string }>(
      "POST",
      "/auth/request-password-reset",
      { email, language: mailLanguage() },
    );
  },
  verifyResetToken(token: string, signal?: AbortSignal) {
    return request<{ valid: boolean }>(
      "GET",
      `/auth/verify-reset-token?token=${encodeURIComponent(token)}`,
      undefined,
      signal,
    );
  },
  resetPassword(token: string, newPassword: string) {
    return request<{ message: string }>("POST", "/auth/reset-password", {
      token,
      new_password: newPassword,
    });
  },
  totp: {
    /** ログイン2段階目。`code`は認証アプリの6桁コード、メールで届いた6桁コード、
     * またはリカバリーコード（`nnnn-nnnn`）。`rememberDevice`なら以後このデバイスでは省く。 */
    async verify(pendingToken: string, code: string, rememberDevice: boolean) {
      const res = await request<AuthResponse & { trusted_device_token?: string | null }>(
        "POST",
        "/auth/totp/verify",
        { pending_token: pendingToken, code, remember_device: rememberDevice },
      );
      if (res.trusted_device_token) setTrustedDeviceToken(res.trusted_device_token);
      return res;
    },
    /** ログイン2段階目のメールコードを送り直す。 */
    resendEmailCode(pendingToken: string) {
      return request<void>("POST", "/auth/two-factor/resend-email", {
        pending_token: pendingToken,
        language: mailLanguage(),
      });
    },
    /** 認証アプリ・リカバリーコードを両方失った場合、登録メールアドレス宛に解除リンクを送る（#65）。 */
    requestDisableEmail(pendingToken: string) {
      return request<void>("POST", "/auth/totp/request-disable-email", {
        pending_token: pendingToken,
        language: mailLanguage(),
      });
    },
    /** メールのリンク（`/totp-disable?token=...`）を踏んだ際にトークンを確定する（#65）。 */
    confirmDisable(token: string) {
      return request<void>("POST", "/auth/totp/confirm-disable", { token });
    },
  },
};

/** Mastodon 互換 OAuth の認可要求（`GET /oauth/authorize` のクエリをそのまま引き継いだもの）。 */
export interface OAuthAuthorizeParams {
  client_id: string;
  redirect_uri: string;
  response_type?: string;
  scope?: string;
  state?: string;
  code_challenge?: string;
  code_challenge_method?: string;
}

export const oauth = {
  /** 承認画面に出すアプリ名（URL のクエリではなく登録内容から引く）。 */
  appInfo(clientId: string) {
    return request<{ name: string; website: string | null }>(
      "GET",
      `/oauth/apps/${encodeURIComponent(clientId)}`,
    );
  },
  /**
   * OAuth 承認画面（`/oauth-connect`）で「承認する」を押した時に呼ぶ。`redirectUrl` が
   * `null` なのは OOB（コードを画面に表示してユーザーがアプリへ手入力する方式）。
   */
  async authorize(params: OAuthAuthorizeParams) {
    const res = await request<{ redirect_url: string | null; code: string }>(
      "POST",
      "/oauth/authorize",
      params,
    );
    return { redirectUrl: res.redirect_url, code: res.code };
  },
};

/** AT Protocol OAuth（Bluesky クライアントの「Bluesky アカウントでログイン」）。 */
export const atprotoOAuth = {
  /** 承認画面に出す内容（クライアント・求められた権限・ログイン中のアカウント）。 */
  request(requestUri: string) {
    return request<AtprotoOAuthRequestInfo>(
      "GET",
      `/atproto-oauth/request?request_uri=${encodeURIComponent(requestUri)}`,
    );
  },
  approve(requestUri: string) {
    return request<{ redirect_url: string }>("POST", "/atproto-oauth/approve", {
      request_uri: requestUri,
    });
  },
  deny(requestUri: string) {
    return request<{ redirect_url: string }>("POST", "/atproto-oauth/deny", {
      request_uri: requestUri,
    });
  },
  /** 設定画面: 連携中のクライアント。 */
  sessions() {
    return request<AtprotoOAuthSession[]>("GET", "/account/atproto-oauth-sessions");
  },
  revokeSession(id: string) {
    return request<void>("DELETE", `/account/atproto-oauth-sessions/${encodeURIComponent(id)}`);
  },
};

export const miauth = {
  /**
   * MiAuth 認可確認画面（`/connect/:sessionId`）で「承認する」を押した時に呼ぶ。
   * `name` はクライアントアプリ名（#60: 発行済みトークン一覧に表示する）。
   */
  authorize(sessionId: string, name?: string) {
    return request<{ ok: boolean }>(
      "POST",
      `/miauth/${encodeURIComponent(sessionId)}/authorize`,
      { name },
    );
  },
};

/** Misskey 旧来の app 認証フロー（app/create 等）の承認確認画面が使う参照情報。 */
export interface MisskeyAuthSessionInfo {
  name: string;
  description: string | null;
  permission: string[];
  callbackUrl: string | null;
}

export const misskeyAppAuth = {
  /** 承認確認画面に出すアプリ名（URL のクエリではなく登録内容から引く）。 */
  sessionInfo(token: string) {
    return request<MisskeyAuthSessionInfo>(
      "GET",
      `/auth-sessions/${encodeURIComponent(token)}`,
    );
  },
  /** 承認確認画面（`/misskey-connect/:token`）で「承認する」を押した時に呼ぶ。 */
  authorize(token: string) {
    return request<{ ok: boolean }>(
      "POST",
      `/auth-sessions/${encodeURIComponent(token)}/authorize`,
    );
  },
};
