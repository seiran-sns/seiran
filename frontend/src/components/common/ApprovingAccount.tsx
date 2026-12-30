import { useTranslation } from "react-i18next";
import { useAuth } from "../../contexts/AuthContext";
import Avatar from "../note/Avatar";
import authStyles from "../../pages/Auth.module.css";
import styles from "./ApprovingAccount.module.css";

/**
 * アプリ連携の承認画面で、どのアカウントとして承認するかを示す欄。承認画面には左ペインが無く、
 * ここに出さないと誰でログインしているのか分からない。違うアカウントなら、ログインし直して
 * 同じ承認画面へ戻れる（`logout()` は戻り先を残す）。
 */
export default function ApprovingAccount({ disabled }: { disabled?: boolean }) {
  const { t } = useTranslation();
  const { user, logout } = useAuth();
  if (!user) return null;
  return (
    <div className={styles.box}>
      <span className={styles.label}>{t("miauth:connect.account")}</span>
      <div className={styles.account}>
        <Avatar url={user.avatar_url} name={user.username} size={48} />
        <span className={styles.username}>@{user.username}</span>
      </div>
      <button
        type="button"
        className={`${authStyles.linkButton} ${styles.switch}`}
        disabled={disabled}
        onClick={() => logout()}
      >
        {t("miauth:atprotoOAuth.switchAccount")}
      </button>
    </div>
  );
}
