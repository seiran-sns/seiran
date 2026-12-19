import { lazy, Suspense, useEffect, useState } from "react";
import { Navigate, Route, Routes, useLocation, useParams, useSearchParams } from "react-router-dom";
import { api } from "./api/client";
import { AuthProvider, useAuth } from "./contexts/AuthContext";
import { RightPaneProvider } from "./contexts/RightPaneContext";
import { HomeFeedProvider } from "./contexts/HomeFeedContext";
import { ComposerProvider } from "./contexts/ComposerContext";
import { SiteMetaProvider } from "./contexts/SiteMetaContext";
import { StreamingProvider } from "./contexts/StreamingContext";
import { BackgroundImportsProvider } from "./contexts/BackgroundImportsContext";
import { ThemeProvider } from "./contexts/ThemeContext";
import { ToastProvider } from "./contexts/ToastContext";
import ReloadRequiredDialog from "./components/common/ReloadRequiredDialog";
import ServerUnavailableDialog from "./components/common/ServerUnavailableDialog";
import HomePage from "./pages/HomePage";

const AboutPage = lazy(() => import("./pages/AboutPage"));
const AccountSettingsPage = lazy(() => import("./pages/AccountSettingsPage"));
const AdminPage = lazy(() => import("./pages/AdminPage"));
const FollowImportSettingsPage = lazy(() => import("./pages/FollowImportSettingsPage"));
const FollowRequestsSettingsPage = lazy(() => import("./pages/FollowRequestsSettingsPage"));
const FeaturesMenuPage = lazy(() => import("./pages/FeaturesMenuPage"));
const ScheduledPostsPage = lazy(() => import("./pages/ScheduledPostsPage"));
const HashtagPage = lazy(() => import("./pages/HashtagPage"));
const ListDetailPage = lazy(() => import("./pages/ListDetailPage"));
const ListsSettingsPage = lazy(() => import("./pages/ListsSettingsPage"));
const AppearanceSettingsPage = lazy(() => import("./pages/AppearanceSettingsPage"));
const AuthCarouselPage = lazy(() => import("./pages/auth/AuthCarouselPage"));
const MessagesPage = lazy(() => import("./pages/MessagesPage"));
const MiAuthConnectPage = lazy(() => import("./pages/MiAuthConnectPage"));
const OAuthConnectPage = lazy(() => import("./pages/OAuthConnectPage"));
const AtprotoOAuthPage = lazy(() => import("./pages/AtprotoOAuthPage"));
const MisskeyConnectPage = lazy(() => import("./pages/MisskeyConnectPage"));
const MutesBlocksSettingsPage = lazy(() => import("./pages/MutesBlocksSettingsPage"));
const NoteDetailPage = lazy(() => import("./pages/NoteDetailPage"));
const NotificationsPage = lazy(() => import("./pages/NotificationsPage"));
const PrivacySettingsPage = lazy(() => import("./pages/PrivacySettingsPage"));
const GuidesSettingsPage = lazy(() => import("./pages/GuidesSettingsPage"));
const ProfilePage = lazy(() => import("./pages/ProfilePage"));
const ProfileEditPage = lazy(() => import("./pages/ProfileEditPage"));
const ResetPassword = lazy(() => import("./pages/ResetPassword"));
const SearchPage = lazy(() => import("./pages/SearchPage"));
const SuspendedAccountPage = lazy(() => import("./pages/SuspendedAccountPage"));
const AppTokensSettingsPage = lazy(() => import("./pages/AppTokensSettingsPage"));
const AppPasswordsSettingsPage = lazy(() => import("./pages/AppPasswordsSettingsPage"));
const Setup = lazy(() => import("./pages/Setup"));
const VerifyEmail = lazy(() => import("./pages/VerifyEmail"));
const GoogleLoginComplete = lazy(() => import("./pages/GoogleLoginComplete"));
const GoogleRegister = lazy(() => import("./pages/GoogleRegister"));
const VerifyEmailChange = lazy(() => import("./pages/VerifyEmailChange"));
const TotpDisable = lazy(() => import("./pages/TotpDisable"));

function RequireAuth({ children }: { children: React.ReactNode }) {
  const { user, loading, suppressLoginRedirect, sessionUnresolved } = useAuth();
  const location = useLocation();
  // バックエンド停止中等で認証状態が未確定なだけの場合はログイン画面へ遷移させない
  // （`ServerUnavailableDialog`がグローバルに通知する）。
  if (loading || sessionUnresolved) return null;
  if (!user) {
    if (suppressLoginRedirect) return <Navigate to="/login" replace />;
    const redirect = encodeURIComponent(location.pathname + location.search);
    return <Navigate to={`/login?redirect=${redirect}`} replace />;
  }
  return <>{children}</>;
}

function RedirectIfAuthed({ children }: { children: React.ReactNode }) {
  const { user, loading } = useAuth();
  const [searchParams] = useSearchParams();
  if (loading) return null;
  if (user) {
    const redirectTo = searchParams.get("redirect");
    return <Navigate to={redirectTo && redirectTo.startsWith("/") ? redirectTo : "/"} replace />;
  }
  return <>{children}</>;
}

/** `/@handle` 形式の permalink（#36）。`@` 始まりのときのみプロフィールを表示。 */
function ProfileByAcct() {
  const { acct } = useParams<{ acct: string }>();
  if (!acct || !acct.startsWith("@")) return <Navigate to="/" replace />;
  return <ProfilePage />;
}

function AppRoutes() {
  const [initialized, setInitialized] = useState<boolean | null>(null);
  const { user } = useAuth();

  useEffect(() => {
    const controller = new AbortController();
    api.setup.status(controller.signal)
      .then(({ initialized }) => setInitialized(initialized))
      .catch(() => setInitialized(true)); // エラー時は初期化済みとして通常フローへ
    return () => controller.abort();
  }, []);

  if (initialized === null) return null;

  if (!initialized) {
    return (
      <Suspense fallback={null}>
        <Setup onComplete={() => setInitialized(true)} />
      </Suspense>
    );
  }

  // 凍結中は、どのURLへアクセスしていても他の全画面をバイパスして専用画面のみを表示する
  // （`GET /api/auth/me`以外の全APIは`extract_auth`が`ACCOUNT_SUSPENDED`で拒否するため）。
  if (user?.is_suspended) {
    return (
      <Suspense fallback={null}>
        <SuspendedAccountPage />
      </Suspense>
    );
  }

  return (
    <Suspense fallback={null}>
      <Routes>
        <Route
          path="/"
          element={
            <RequireAuth>
              <HomePage />
            </RequireAuth>
          }
        />
        <Route
          path="/search"
          element={
            <RequireAuth>
              <SearchPage />
            </RequireAuth>
          }
        />
        <Route
          path="/notifications"
          element={
            <RequireAuth>
              <NotificationsPage />
            </RequireAuth>
          }
        />
        {/* ポスト詳細はログイン不要で閲覧できる（未ログイン時のアクション操作はAPI側の401で弾かれる）。 */}
        <Route path="/notes/:id" element={<NoteDetailPage />} />
        {/* 「このサイトについて」もログイン不要（ログイン画面からも開く）。 */}
        <Route path="/about" element={<AboutPage />} />
        <Route path="/profile" element={<ProfilePage />} />
        <Route
          path="/admin/:slug?"
          element={
            <RequireAuth>
              <AdminPage />
            </RequireAuth>
          }
        />
        <Route path="/settings" element={<Navigate to="/settings/account" replace />} />
        <Route
          path="/settings/account"
          element={
            <RequireAuth>
              <AccountSettingsPage />
            </RequireAuth>
          }
        />
        <Route
          path="/settings/mutes-blocks"
          element={
            <RequireAuth>
              <MutesBlocksSettingsPage />
            </RequireAuth>
          }
        />
        <Route
          path="/settings/profile"
          element={
            <RequireAuth>
              <ProfileEditPage />
            </RequireAuth>
          }
        />
        <Route
          path="/settings/lists"
          element={
            <RequireAuth>
              <ListsSettingsPage />
            </RequireAuth>
          }
        />
        <Route
          path="/settings/appearance"
          element={
            <RequireAuth>
              <AppearanceSettingsPage />
            </RequireAuth>
          }
        />
        <Route
          path="/settings/privacy"
          element={
            <RequireAuth>
              <PrivacySettingsPage />
            </RequireAuth>
          }
        />
        <Route
          path="/settings/guides"
          element={
            <RequireAuth>
              <GuidesSettingsPage />
            </RequireAuth>
          }
        />
        <Route
          path="/settings/app-tokens"
          element={
            <RequireAuth>
              <AppTokensSettingsPage />
            </RequireAuth>
          }
        />
        <Route
          path="/settings/app-passwords"
          element={
            <RequireAuth>
              <AppPasswordsSettingsPage />
            </RequireAuth>
          }
        />
        <Route
          path="/settings/follow-import"
          element={
            <RequireAuth>
              <FollowImportSettingsPage />
            </RequireAuth>
          }
        />
        <Route
          path="/features"
          element={
            <RequireAuth>
              <FeaturesMenuPage />
            </RequireAuth>
          }
        />
        <Route
          path="/features/follow-requests"
          element={
            <RequireAuth>
              <FollowRequestsSettingsPage />
            </RequireAuth>
          }
        />
        {/* 承認待ちフォローは設定から「機能」へ移った。ブックマーク等の古い URL を移動先へ送る。 */}
        <Route path="/settings/follow-requests" element={<Navigate to="/features/follow-requests" replace />} />
        <Route
          path="/features/scheduled-posts"
          element={
            <RequireAuth>
              <ScheduledPostsPage />
            </RequireAuth>
          }
        />
        <Route
          path="/lists/:id"
          element={
            <RequireAuth>
              <ListDetailPage />
            </RequireAuth>
          }
        />
        <Route
          path="/tags/:name"
          element={
            <RequireAuth>
              <HashtagPage />
            </RequireAuth>
          }
        />
        <Route
          path="/messages"
          element={
            <RequireAuth>
              <MessagesPage />
            </RequireAuth>
          }
        />
        <Route
          path="/messages/new"
          element={
            <RequireAuth>
              <MessagesPage compose />
            </RequireAuth>
          }
        />
        <Route
          path="/messages/:threadRootId"
          element={
            <RequireAuth>
              <MessagesPage />
            </RequireAuth>
          }
        />
        <Route
          path="/connect/:sessionId"
          element={
            <RequireAuth>
              <MiAuthConnectPage />
            </RequireAuth>
          }
        />
        <Route
          path="/oauth-connect"
          element={
            <RequireAuth>
              <OAuthConnectPage />
            </RequireAuth>
          }
        />
        <Route
          path="/oauth-atproto"
          element={
            <RequireAuth>
              <AtprotoOAuthPage />
            </RequireAuth>
          }
        />
        <Route
          path="/misskey-connect/:token"
          element={
            <RequireAuth>
              <MisskeyConnectPage />
            </RequireAuth>
          }
        />
        {/* ユーザープロフィールもログイン不要で閲覧できる（未ログイン時のフォロー操作はガイダンス表示に差し替え）。 */}
        <Route path="/:acct" element={<ProfileByAcct />} />
        <Route
          path="/login"
          element={
            <RedirectIfAuthed>
              <AuthCarouselPage />
            </RedirectIfAuthed>
          }
        />
        <Route
          path="/register"
          element={
            <RedirectIfAuthed>
              <AuthCarouselPage />
            </RedirectIfAuthed>
          }
        />
        <Route
          path="/register/migrate"
          element={
            <RedirectIfAuthed>
              <AuthCarouselPage />
            </RedirectIfAuthed>
          }
        />
        <Route
          path="/signup/google"
          element={
            <RedirectIfAuthed>
              <AuthCarouselPage />
            </RedirectIfAuthed>
          }
        />
        <Route
          path="/forgot-password"
          element={
            <RedirectIfAuthed>
              <AuthCarouselPage />
            </RedirectIfAuthed>
          }
        />
        <Route
          path="/login/google"
          element={
            <RedirectIfAuthed>
              <GoogleLoginComplete />
            </RedirectIfAuthed>
          }
        />
        <Route
          path="/register/google"
          element={
            <RedirectIfAuthed>
              <GoogleRegister />
            </RedirectIfAuthed>
          }
        />
        <Route path="/verify-email" element={<VerifyEmail />} />
        <Route path="/verify-email-change" element={<VerifyEmailChange />} />
        <Route path="/totp-disable" element={<TotpDisable />} />
        <Route path="/reset-password" element={<ResetPassword />} />
      </Routes>
    </Suspense>
  );
}

export default function App() {
  return (
    <ThemeProvider>
      <SiteMetaProvider>
        <ToastProvider>
          <AuthProvider>
            <StreamingProvider>
              <BackgroundImportsProvider>
                <RightPaneProvider>
                  <HomeFeedProvider>
                    <ComposerProvider>
                      <AppRoutes />
                      <ReloadRequiredDialog />
                      <ServerUnavailableDialog />
                    </ComposerProvider>
                  </HomeFeedProvider>
                </RightPaneProvider>
              </BackgroundImportsProvider>
            </StreamingProvider>
          </AuthProvider>
        </ToastProvider>
      </SiteMetaProvider>
    </ThemeProvider>
  );
}
