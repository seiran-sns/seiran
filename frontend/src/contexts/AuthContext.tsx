import { createContext, useContext, useEffect, useState } from "react";
import { useNavigate } from "react-router-dom";
import i18n from "../i18n";
import { api, User, getToken, setUnauthorizedHandler } from "../api/client";
import { resolveSession } from "./authSession";

/** サーバーに保存された言語設定（#55）があれば、ブラウザ判定・localStorage より優先して適用する。 */
function applyLanguagePreference(user: User) {
  if (user.language_preference) {
    i18n.changeLanguage(user.language_preference);
  }
}

/** 最後にログイン（またはアカウント作成）したときのブラウザのタイムゾーンをサーバーに記録する
 * （日付だけの検索条件を Mastodon 互換 API 等でもその人の暦の日付として解釈するため）。
 * 記録できなくてもログインは妨げない。 */
function recordBrowserTimeZone() {
  const timeZone = Intl.DateTimeFormat().resolvedOptions().timeZone;
  if (!timeZone) return;
  api.account.updateTimeZone(timeZone).catch(() => {});
}

interface AuthContextValue {
  user: User | null;
  loading: boolean;
  login: (token: string, user: User) => void;
  /** ログイン中のユーザー情報の一部を、サーバーで更新した直後にローカルへ反映する。 */
  updateUser: (patch: Partial<User>) => void;
  /**
   * `preserveRedirect: false`（既定は`true`）を指定すると、ログアウトを検知した
   * `RequireAuth`が`/login`へリダイレクトする際に`?redirect=`を付与しない
   * （ホームへ戻したい設定画面の「ログアウト」ボタン等の明示的操作向け）。
   * トークン失効（401）検知による自動ログアウトは既定どおり`?redirect=`を残し、
   * 再ログイン後に元の画面へ戻れるようにする。
   */
  logout: (opts?: { preserveRedirect?: boolean }) => void;
  /** `logout({ preserveRedirect: false })`直後の1回だけ`true`。`RequireAuth`が参照する。 */
  suppressLoginRedirect: boolean;
  /**
   * `/auth/me`がリトライしても解決できない（バックエンド停止中の接続失敗・5xx等）状態。
   * `true`の間は認証状態が未確定なだけで未ログインと確定したわけではないため、
   * `RequireAuth`はログイン画面へ遷移させず`ServerUnavailableDialog`を表示する。
   */
  sessionUnresolved: boolean;
}

const AuthContext = createContext<AuthContextValue>({
  user: null,
  loading: true,
  login: () => {},
  updateUser: () => {},
  logout: () => {},
  suppressLoginRedirect: false,
  sessionUnresolved: false,
});

export function AuthProvider({ children }: { children: React.ReactNode }) {
  const [user, setUser] = useState<User | null>(null);
  const [loading, setLoading] = useState(true);
  const [suppressLoginRedirect, setSuppressLoginRedirect] = useState(false);
  const [sessionUnresolved, setSessionUnresolved] = useState(false);
  const navigate = useNavigate();

  useEffect(() => {
    if (!getToken()) {
      setLoading(false);
      return;
    }

    let cancelled = false;

    resolveSession(() => api.auth.me()).then((result) => {
      if (cancelled) return;
      if (result.kind === "authenticated") {
        localStorage.setItem("seiran_token", result.user.token);
        setUser(result.user);
        applyLanguagePreference(result.user);
        setSessionUnresolved(false);
      } else if (result.kind === "expired") {
        // 明示的な認証失効（401）だけがログアウトすべき理由。
        // それ以外（バックエンド再起動中の接続失敗・5xx等）でトークンを消すと、
        // 再起動のたびにログイン状態が失われてしまう（#108）。
        localStorage.removeItem("seiran_token");
        setSessionUnresolved(false);
      } else {
        // "unresolved": トークンを保持したまま諦める。バックエンドが落ちているだけで
        // 未ログインと確定したわけではないため、ログイン画面へは遷移させない
        // （`RequireAuth`が`sessionUnresolved`を見て判断する）。
        setSessionUnresolved(true);
      }
      setLoading(false);
    });

    return () => {
      cancelled = true;
    };
  }, []);

  function login(token: string, user: User) {
    setSuppressLoginRedirect(false);
    localStorage.setItem("seiran_token", token);
    setUser(user);
    applyLanguagePreference(user);
    recordBrowserTimeZone();
  }

  function updateUser(patch: Partial<User>) {
    setUser((current) => (current ? { ...current, ...patch } : current));
  }

  function logout(opts?: { preserveRedirect?: boolean }) {
    setSuppressLoginRedirect(opts?.preserveRedirect === false);
    localStorage.removeItem("seiran_token");
    setUser(null);
  }

  // トークン失効時（401）にログイン画面へ誘導する共通処理。
  // 任意のAPIの401だけでは即座にログアウトせず、/auth/me でセッション失効を
  // 再確認する。バックエンド停止中にプロキシ等から一時的な401が返っても、
  // トークンと表示中のログイン状態を失わないため（#108）。
  useEffect(() => {
    let active = true;
    let verificationInFlight = false;

    setUnauthorizedHandler(() => {
      if (verificationInFlight) return;
      verificationInFlight = true;

      void resolveSession(() => api.auth.me())
        .then((result) => {
          if (!active) return;
          if (result.kind === "expired") {
            logout();
            navigate("/login", { replace: true });
          } else if (result.kind === "authenticated") {
            localStorage.setItem("seiran_token", result.user.token);
            setUser(result.user);
            applyLanguagePreference(result.user);
            setSessionUnresolved(false);
          } else {
            setSessionUnresolved(true);
          }
        })
        .finally(() => {
          verificationInFlight = false;
        });
    });
    return () => {
      active = false;
      setUnauthorizedHandler(null);
    };
  }, [navigate]);

  // sessionUnresolved（バックエンド停止中等で認証状態が未確定）の間、復旧を検知するため
  // 短い間隔で`/auth/me`を再試行する。ここでのリトライは`resolveSession`自身の
  // リトライ（1s/2s/4s）と二重にしないよう1回勝負にする。
  useEffect(() => {
    if (!sessionUnresolved) return;
    const interval = setInterval(() => {
      void resolveSession(() => api.auth.me(), []).then((result) => {
        if (result.kind === "authenticated") {
          localStorage.setItem("seiran_token", result.user.token);
          setUser(result.user);
          applyLanguagePreference(result.user);
          setSessionUnresolved(false);
        } else if (result.kind === "expired") {
          logout();
          navigate("/login", { replace: true });
        }
        // "unresolved" ならそのまま次回のポーリングまで待つ。
      });
    }, 5000);
    return () => clearInterval(interval);
  }, [sessionUnresolved, navigate]);

  return (
    <AuthContext.Provider
      value={{ user, loading, login, updateUser, logout, suppressLoginRedirect, sessionUnresolved }}
    >
      {children}
    </AuthContext.Provider>
  );
}

export function useAuth() {
  return useContext(AuthContext);
}
