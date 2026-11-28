import { Fragment, useEffect, useRef, useState } from "react";
import { Link, NavLink, useLocation, useNavigate } from "react-router-dom";
import { useTranslation } from "react-i18next";
import { useAuth } from "../../contexts/AuthContext";
import { useSiteMeta } from "../../contexts/SiteMetaContext";
import { useStreamingContext } from "../../contexts/StreamingContext";
import { canAccessAdminPage } from "../../lib/roles";
import ServerInfoDialog from "../common/ServerInfoDialog";
import UiIcon from "../common/UiIcon";
import { useMigrationImportActive } from "../../hooks/useMigrationImport";
import styles from "./AppShell.module.css";
import { SETTINGS_MENU_ITEMS } from "../settings/settingsMenuItems";
import { useBackgroundImports } from "../../contexts/BackgroundImportsContext";

interface NavItem {
  to: string;
  icon: string;
  labelKey: string;
  badge?: number;
  /** 件数の無い「続いている処理がある」印（明滅する赤丸）。 */
  dot?: boolean;
  /** 件数バッジとは別の「予約投稿がある」印（🕒）。件数バッジがあればそちらを優先して出す。 */
  clock?: boolean;
}

const NAV_ITEMS: NavItem[] = [
  { to: "/", icon: "🏠", labelKey: "leftNav.home" },
  { to: "/search", icon: "🔍", labelKey: "leftNav.search" },
  { to: "/notifications", icon: "🔔", labelKey: "leftNav.notifications" },
  { to: "/messages", icon: "✉️", labelKey: "leftNav.messages" },
  { to: "/settings/lists", icon: "📋", labelKey: "leftNav.lists" },
  { to: "/features", icon: "🧰", labelKey: "leftNav.features" },
];

interface LeftNavProps {
  onCompose: () => void;
  onOpenTarget: () => void;
  onItemClick?: () => void;
}

export default function LeftNav({ onCompose, onOpenTarget, onItemClick }: LeftNavProps) {
  const { t } = useTranslation();
  const { user, logout } = useAuth();
  const site = useSiteMeta();
  const { dmUnreadCount, followRequestCount, scheduledPostCounts, unread, openReportCount } =
    useStreamingContext();
  const { followImportActive, emojiImportActive } = useBackgroundImports();
  const location = useLocation();
  const navigate = useNavigate();
  const [settingsOpen, setSettingsOpen] = useState(false);
  const settingsWrapRef = useRef<HTMLDivElement>(null);
  const [serverInfoOpen, setServerInfoOpen] = useState(false);
  // Bluesky からの転入の取り込みが裏で続いている間は、設定 > インポートへ誘う印を出す。
  const migrationImportActive = useMigrationImportActive();

  const baseItems = NAV_ITEMS.map((item) => {
    if (item.to === "/messages") return { ...item, badge: dmUnreadCount };
    if (item.to === "/notifications") return { ...item, badge: unread };
    if (item.to === "/features") {
      // 承認待ちフォローと投稿できなかった予約は対応が要るので件数バッジ、投稿待ちの予約は
      // あることが分かればよいので🕒にする（両方あれば件数バッジだけを出す）。
      return {
        ...item,
        badge: followRequestCount + scheduledPostCounts.failed,
        clock: scheduledPostCounts.pending > 0,
      };
    }
    return item;
  });
  const settingsDot = migrationImportActive || followImportActive;
  const navItems = canAccessAdminPage(user?.role)
    ? [...baseItems, { to: "/admin", icon: "🛡️", labelKey: "leftNav.admin", badge: openReportCount, dot: emojiImportActive }]
    : baseItems;

  // ポップアップは外側のクリック・Escで閉じる。
  useEffect(() => {
    if (!settingsOpen) return;
    function onDown(e: MouseEvent) {
      if (!settingsWrapRef.current?.contains(e.target as Node)) setSettingsOpen(false);
    }
    function onKey(e: KeyboardEvent) {
      if (e.key === "Escape") setSettingsOpen(false);
    }
    document.addEventListener("mousedown", onDown);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDown);
      document.removeEventListener("keydown", onKey);
    };
  }, [settingsOpen]);

  function handleLogout() {
    setSettingsOpen(false);
    onItemClick?.();
    // preserveRedirect: false により、未認証化を検知したRequireAuthが
    // `?redirect=`無しの`/login`へ遷移する（明示的なログアウトなのでホームへ
    // 戻したい。自分でnavigate()も呼ぶと、react-router-dom v7でのnavigate()の
    // transitionラップとRequireAuthの再描画が競合し、redirect付与が
    // 意図せず勝ってしまうことがあるため、ここでは呼ばずRequireAuthに委ねる）。
    logout({ preserveRedirect: false });
  }


  return (
    <nav className={styles.leftNav}>
      <div className={styles.logo}>
        {site.iconUrl && <img src={site.iconUrl} alt="" className={styles.logoIcon} />}
        <span className={styles.logoText}>{site.name}</span>
      </div>

      {/* 未ログインでは、ホーム〜投稿のユーザー向け項目はどれもログインを求めるだけなので出さない
          （ログインボタンと「このサイトについて」だけを残す）。 */}
      {user && (
        <>
        <ul className={styles.navList}>
          {navItems.map((item) => (
            <Fragment key={item.to}>
              <li>
                <NavLink
                  to={item.to}
                  end={item.to === "/"}
                  className={({ isActive }) =>
                    `${styles.navLink} ${isActive ? styles.navLinkActive : ""}`
                  }
                  onClick={() => onItemClick?.()}
                >
                  <UiIcon emoji={item.icon} className={styles.navIcon} />
                  <span className={styles.navLabel}>{t(`nav:${item.labelKey}`)}</span>
                  <span className={styles.navTooltip}>{t(`nav:${item.labelKey}`)}</span>
                  {!!item.badge && <span className={styles.navBadge}>{item.badge > 99 ? "99+" : item.badge}</span>}
                  {!item.badge && item.dot && <span className={styles.navDot} aria-hidden="true" />}
                  {!item.badge && !item.dot && item.clock && (
                    <span className={styles.navClock} title={t("nav:leftNav.scheduledPostsPending")}>
                      <UiIcon emoji="🕒" />
                    </span>
                  )}
                </NavLink>
              </li>
              {item.to === "/search" && (
                <li>
                  <button
                    type="button"
                    className={styles.navLink}
                    onClick={() => {
                      onItemClick?.();
                      onOpenTarget();
                    }}
                  >
                    <UiIcon emoji="🔗" className={styles.navIcon} />
                    <span className={styles.navLabel}>{t("nav:leftNav.openTarget")}</span>
                    <span className={styles.navTooltip}>{t("nav:leftNav.openTarget")}</span>
                  </button>
                </li>
              )}
            </Fragment>
          ))}
        </ul>

        <button
          className={styles.composeBtn}
          onClick={() => {
            onItemClick?.();
            onCompose();
          }}
        >
          <UiIcon emoji="✏️" className={styles.navIcon} />
          <span className={styles.navLabel}>{t("nav:leftNav.composeLabel")}</span>
          <span className={styles.navTooltip}>{t("nav:leftNav.composeLabel")}</span>
        </button>
        </>
      )}

      <div className={styles.navFooter}>
        {user ? (
          <>
            <Link
              to={`/@${user.username}`}
              className={styles.userChip}
              onClick={() => onItemClick?.()}
              title={t("nav:leftNav.profileTitle")}
            >
              <span className={styles.userAvatar}>
                {user.avatar_url ? (
                  <img src={user.avatar_url} alt="" className={styles.userAvatarImg} />
                ) : (
                  user.username[0]?.toUpperCase() ?? "?"
                )}
              </span>
              <span className={styles.navLabel}>@{user.username}</span>
            </Link>
            <div className={styles.settingsWrap} ref={settingsWrapRef}>
              <button
                type="button"
                className={styles.settingsBtn}
                onClick={() => setSettingsOpen((v) => !v)}
                title={t("nav:leftNav.settings")}
                aria-label={t("nav:leftNav.settings")}
                aria-haspopup="menu"
                aria-expanded={settingsOpen}
              >
                <UiIcon emoji="⚙️" />
                {settingsDot && <span className={styles.navDot} aria-hidden="true" />}
              </button>
              {settingsOpen && (
                <div className={styles.settingsPopover} role="menu">
                  {SETTINGS_MENU_ITEMS.map((item) => (
                    <button
                      key={item.labelKey}
                      type="button"
                      role="menuitem"
                      className={styles.settingsItem}
                      onClick={() => {
                        setSettingsOpen(false);
                        onItemClick?.();
                        if (item.to) navigate(item.to);
                      }}
                    >
                      <UiIcon emoji={item.icon} />
                      <span>{t(`account:${item.labelKey}`)}</span>
                      {item.to === "/settings/follow-import" && settingsDot && (
                        <span className={styles.navDot} aria-hidden="true" />
                      )}
                    </button>
                  ))}
                  <button
                    type="button"
                    role="menuitem"
                    className={`${styles.settingsItem} ${styles.settingsItemDanger}`}
                    onClick={handleLogout}
                  >
                    <UiIcon emoji="⏻" />
                    <span>{t("nav:leftNav.logoutTitle")}</span>
                  </button>
                </div>
              )}
            </div>
          </>
        ) : (
          // 未ログイン状態でポスト詳細等を閲覧中の場合、現在の画面を`redirect`に載せてログインへ誘導する。
          <Link
            to={`/login?redirect=${encodeURIComponent(location.pathname + location.search)}`}
            className={styles.loginBtn}
            onClick={() => onItemClick?.()}
            title={t("nav:leftNav.loginTitle")}
          >
            {/* 左メニューがアイコンのみ幅（769〜900px）に畳まれた際、ラベルが消えて
                空ボタンになるのを防ぐアイコン。通常幅・モバイルドロワーでは非表示。 */}
            <UiIcon emoji="🔑" className={styles.loginIcon} />
            <span className={styles.navLabel}>{t("nav:leftNav.loginLabel")}</span>
          </Link>
        )}
      </div>

      {/* 常用はしないが大事な入口なので、Web サイトのフッターと同じ位置に置く。幅が足りなければ
          項目単位で2段に折り返す（`.siteLinks`）。 */}
      <div className={styles.siteLinks}>
        <Link
          to="/about"
          className={styles.siteLink}
          onClick={() => onItemClick?.()}
          title={t("nav:leftNav.about")}
        >
          <UiIcon emoji="ℹ️" className={styles.aboutIcon} />
          <span className={styles.siteLinkLabel}>{t("nav:leftNav.about")}</span>
        </Link>
        <button
          type="button"
          className={`${styles.siteLink} ${styles.poweredBy}`}
          onClick={() => setServerInfoOpen(true)}
        >
          {t("nav:leftNav.poweredBy")}
        </button>
      </div>
      <ServerInfoDialog open={serverInfoOpen} onClose={() => setServerInfoOpen(false)} />
    </nav>
  );
}
