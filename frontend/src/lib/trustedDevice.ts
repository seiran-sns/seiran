const KEY = "seiran.trustedDeviceToken";

/** 「このデバイスで二段階認証は不要」で受け取った信頼済みデバイスのトークン。ログインのたびに送り、
 * サーバーが有効と判断すれば二段階認証を省く。ストレージが使えない環境では何も記憶しない。 */
export function getTrustedDeviceToken(): string | undefined {
  try {
    return localStorage.getItem(KEY) ?? undefined;
  } catch {
    return undefined;
  }
}

export function setTrustedDeviceToken(token: string): void {
  try {
    localStorage.setItem(KEY, token);
  } catch {
    // ストレージが使えないときは記憶できない（次回も二段階目が出るだけ）。
  }
}
