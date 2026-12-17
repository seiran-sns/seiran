import { useEffect, useRef, useState } from "react";
import { Link, useNavigate, useSearchParams } from "react-router-dom";
import { useTranslation } from "react-i18next";
import { api, getErrorMessage } from "../api/client";
import { useAuth } from "../contexts/AuthContext";
import styles from "./Auth.module.css";

/**
 * Google 認証でログインできたあとの戻り先（`/login/google?ticket=...`）。コールバックが渡した
 * 一回限りのチケットを、通常のログインと同じ応答（トークン + ユーザー情報）に引き換える。
 */
export default function GoogleLoginComplete() {
  const { t } = useTranslation();
  const [searchParams] = useSearchParams();
  const navigate = useNavigate();
  const { login } = useAuth();
  const [error, setError] = useState("");
  // StrictMode の二重実行でチケットを2回引き換えない（2回目は消費済みで失敗する）。
  const started = useRef(false);

  useEffect(() => {
    if (started.current) return;
    started.current = true;
    const ticket = searchParams.get("ticket");
    if (!ticket) {
      navigate("/login?google_error=GOOGLE_TICKET_INVALID", { replace: true });
      return;
    }
    api.auth.google
      .finishLogin(ticket)
      .then((res) => {
        login(res.token, res.user);
        navigate("/", { replace: true });
      })
      .catch((err) => setError(getErrorMessage(err)));
  }, [searchParams, login, navigate]);

  return (
    <div className={styles.container}>
      <div className={styles.card}>
        <h1 className={styles.title}>{t("common:appName")}</h1>
        {error ? (
          <>
            <p className={styles.error} style={{ textAlign: "center" }}>{error}</p>
            <p className={styles.link} style={{ marginTop: "1rem" }}>
              <Link to="/login">{t("auth:forgotPassword.backToLoginLink")}</Link>
            </p>
          </>
        ) : (
          <p style={{ textAlign: "center", color: "#a0aec0" }}>{t("auth:googleComplete.signingIn")}</p>
        )}
      </div>
    </div>
  );
}
