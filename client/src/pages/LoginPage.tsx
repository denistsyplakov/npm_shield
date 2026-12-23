import { type SubmitEvent, useState } from "react";

import { errorMessage, signIn } from "../api";

export function LoginPage({ onSignIn }: { onSignIn: () => void }) {
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string>();
  const [isPending, setIsPending] = useState(false);

  async function handleSubmit(event: SubmitEvent) {
    event.preventDefault();
    setError(undefined);
    setIsPending(true);
    try {
      await signIn(username, password);
      onSignIn();
    } catch (error) {
      setError(errorMessage(error));
      setIsPending(false);
    }
  }

  return (
    <main className="page">
      <form className="panel login" onSubmit={(event) => void handleSubmit(event)}>
        <h1>Вход</h1>
        <label className="field">
          Имя пользователя
          <input
            className="input"
            autoComplete="username"
            autoFocus
            required
            value={username}
            onChange={(event) => setUsername(event.target.value)}
          />
        </label>
        <label className="field">
          Пароль
          <input
            className="input"
            type="password"
            autoComplete="current-password"
            required
            value={password}
            onChange={(event) => setPassword(event.target.value)}
          />
        </label>
        {error && (
          <p className="message message-error" role="alert">
            {error}
          </p>
        )}
        <button type="submit" className="button button-primary" disabled={isPending}>
          Войти
        </button>
      </form>
    </main>
  );
}
