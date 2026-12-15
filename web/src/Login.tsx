import { useEffect, useState } from "react";
import { api, setCsrf, type AuthProviders } from "./api";
import { Actions, Button, Field, FieldError, Form, Input } from "./ui";

type LoginReply = { csrf?: string; totpRequired?: boolean; totpEnrollRequired?: boolean; pending?: string };

/**
 * The login page. The password form is always there; "Sign in with GitHub" and
 * "Sign in with SSO" appear only when the server says they are configured.
 * Proxy mode never shows this page: the proxy has already logged the user in.
 */
export function Login({ onDone }: { onDone: () => void }) {
  const [providers, setProviders] = useState<AuthProviders | null>(null);
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [pending, setPending] = useState<string | null>(null);
  const [code, setCode] = useState("");
  const [busy, setBusy] = useState(false);
  // A failed redirect sign-in comes back as /?loginError=…
  const [error, setError] = useState<string | null>(() => new URLSearchParams(window.location.search).get("loginError"));

  useEffect(() => {
    // The password form works without this; a failure just hides the other buttons.
    api<AuthProviders>("GET", "/api/auth/providers")
      .then(setProviders)
      .catch(() => {});
  }, []);

  const run = async (f: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await f();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  const finish = (r: LoginReply) => {
    if (r.csrf) setCsrf(r.csrf);
    onDone();
  };
  const submit = () =>
    run(async () => {
      if (pending) {
        finish(await api<LoginReply>("POST", "/api/auth/login/totp", { pending, code: code.trim() }));
        return;
      }
      const r = await api<LoginReply>("POST", "/api/auth/login", { username, password });
      if (r.totpRequired && r.pending) setPending(r.pending);
      else if (r.totpEnrollRequired) setError("Two-factor sign-in is required: enroll an authenticator first.");
      else finish(r);
    });
  const github = () =>
    run(async () => {
      const r = await api<{ url: string }>("GET", "/api/auth/github/login");
      window.location.href = r.url;
    });

  return (
    <div className="login">
      <h1>Sign in to harn</h1>
      {providers?.github && (
        <Button variant="primary" disabled={busy} onClick={github}>
          Sign in with GitHub
        </Button>
      )}
      {providers?.oidc && (
        <a className="login-sso" href="/api/auth/oidc/login">
          Sign in with SSO
        </a>
      )}
      <Form
        onSubmit={(e) => {
          e.preventDefault();
          submit();
        }}
      >
        {pending ? (
          <Field label="Authenticator code">
            <Input autoFocus value={code} onChange={(e) => setCode(e.target.value)} autoComplete="one-time-code" />
          </Field>
        ) : (
          <>
            <Field label="Username">
              <Input autoFocus value={username} onChange={(e) => setUsername(e.target.value)} autoComplete="username" />
            </Field>
            <Field label="Password">
              <Input
                type="password"
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                autoComplete="current-password"
              />
            </Field>
          </>
        )}
        {error && <FieldError>{error}</FieldError>}
        <Actions>
          <Button type="submit" variant="primary" disabled={busy}>
            Sign in
          </Button>
        </Actions>
      </Form>
    </div>
  );
}
