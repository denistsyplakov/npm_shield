import { useEffect, useState } from "react";
import { Navigate, NavLink, Outlet, Route, Routes } from "react-router";

import { ApiError, checkSession, errorMessage, onSessionEnd, signOut } from "./api";
import { AuditLogPage } from "./pages/AuditLogPage";
import { LoginPage } from "./pages/LoginPage";
import { SettingsPage } from "./pages/SettingsPage";
import { StatsPage } from "./pages/StatsPage";
import { VersionsPage } from "./pages/VersionsPage";

type Session = "checking" | "signed-in" | "signed-out" | { error: string };

export function App() {
  const [session, setSession] = useState<Session>("checking");

  useEffect(() => onSessionEnd(() => setSession("signed-out")), []);

  useEffect(() => {
    const controller = new AbortController();
    checkSession(controller.signal).then(
      () => setSession("signed-in"),
      (error: unknown) => {
        const isHandled = error instanceof ApiError && error.status === 401;
        if (!controller.signal.aborted && !isHandled) {
          setSession({ error: errorMessage(error) });
        }
      },
    );
    return () => controller.abort();
  }, []);

  if (session === "signed-in") {
    return (
      <Routes>
        <Route element={<Layout onSignOut={() => setSession("signed-out")} />}>
          <Route index element={<VersionsPage />} />
          <Route path="stats" element={<StatsPage />} />
          <Route path="audit-log" element={<AuditLogPage />} />
          <Route path="settings" element={<SettingsPage />} />
          <Route path="*" element={<Navigate to="/" replace />} />
        </Route>
      </Routes>
    );
  }
  // The address does not change, so after signing in the user gets the page they opened.
  return (
    <>
      <Header />
      {session === "signed-out" && <LoginPage onSignIn={() => setSession("signed-in")} />}
      {typeof session === "object" && (
        <main className="page">
          <p className="message message-error" role="alert">
            {session.error}. Обновите страницу, чтобы повторить.
          </p>
        </main>
      )}
    </>
  );
}

function Layout({ onSignOut }: { onSignOut: () => void }) {
  const [error, setError] = useState<string>();

  async function handleSignOut() {
    setError(undefined);
    try {
      await signOut();
      onSignOut();
    } catch (error) {
      setError(errorMessage(error));
    }
  }

  return (
    <>
      <Header>
        <nav className="menu">
          <NavLink to="/" end>
            Версии
          </NavLink>
          <NavLink to="/stats">Статистика</NavLink>
          <NavLink to="/audit-log">Журнал</NavLink>
          <NavLink to="/settings">Настройки</NavLink>
        </nav>
        <button type="button" className="sign-out" onClick={() => void handleSignOut()}>
          Выйти
        </button>
      </Header>
      <main className="page">
        {error && (
          <p className="message message-error" role="alert">
            Не удалось выйти: {error}
          </p>
        )}
        <Outlet />
      </main>
    </>
  );
}

function Header({ children }: { children?: React.ReactNode }) {
  return (
    <header className="header">
      <div className="header-content">
        <span className="brand">npm Age-Gating Proxy</span>
        {children}
      </div>
    </header>
  );
}
