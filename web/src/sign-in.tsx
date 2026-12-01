import { useState } from "react";
import { errorMessage, post } from "./api";
import { Button, Card, Field, Input, link, muted, Notice } from "./ui";

export interface Session {
  username: string;
  role: "admin" | "user";
  gateway: string;
}

export function loginUrl() {
  const { pathname, search, hash } = window.location;
  if (pathname === "/" && !search && !hash) return "/login";
  return "/login?" + new URLSearchParams({ next: pathname + search + hash });
}

function afterLogin() {
  const target = new URLSearchParams(window.location.search).get("next");
  if (target?.startsWith("/")) {
    try {
      const url = new URL(target, window.location.origin);
      if (url.origin === window.location.origin && /^\/(?:$|(?:workers|settings|benchmarks|keys)(?:\/|$))/.test(url.pathname)) {
        return url.pathname + url.search + url.hash;
      }
    } catch {
      return "/";
    }
  }
  return "/";
}

export function SignIn({ signup = false }: { signup?: boolean }) {
  const token = signup ? new URLSearchParams(window.location.hash.slice(1)).get("invite") : null;
  const [error, setError] = useState("");
  const [working, setWorking] = useState(false);

  return <main className="mx-auto flex min-h-dvh w-full max-w-[28rem] items-center px-5 py-10">
    <div className="w-full space-y-5">
      <div className="flex items-center gap-3">
        <span aria-hidden="true" className="grid size-9 place-items-center rounded-lg bg-slate-950 font-mono text-lg text-white">I</span>
        <span className="text-xl font-semibold tracking-tight">Inferic</span>
      </div>
      <Card>
        <h1 className="text-2xl font-semibold tracking-tight">{signup ? "Create your account" : "Sign in"}</h1>
        {signup && !token ? <div className="mt-4 space-y-3">
          <Notice tone="error">Open the invitation link to create an account.</Notice>
          <a className={link} href="/login">Go to sign in</a>
        </div> : <form className="mt-5 space-y-4" onSubmit={async event => {
          event.preventDefault();
          const fields = new FormData(event.currentTarget);
          setWorking(true);
          setError("");
          try {
            await post(signup ? "/api/auth/signup" : "/api/auth/login", {
              username: fields.get("username"),
              password: fields.get("password"),
              ...(signup ? { token } : {}),
            });
            window.location.replace(signup ? "/settings?tab=keys" : afterLogin());
          } catch (error) {
            setError(errorMessage(error));
            setWorking(false);
          }
        }}>
          <Field label="Username">
            <Input required name="username" autoComplete="username" autoCapitalize="none" spellCheck={false}
              minLength={signup ? 3 : undefined} maxLength={40} className="w-full" />
          </Field>
          <Field label="Password" hint={signup ? "Use at least 12 characters." : undefined}>
            <Input required type="password" name="password" autoComplete={signup ? "new-password" : "current-password"}
              minLength={signup ? 12 : undefined} maxLength={256} className="w-full" />
          </Field>
          {error && <Notice tone="error">{error}</Notice>}
          <Button type="submit" variant="primary" disabled={working} className="w-full">
            {working ? "Working…" : signup ? "Create account" : "Sign in"}
          </Button>
          {signup && <p className={muted}>Already have an account? <a className={link} href="/login">Sign in</a></p>}
        </form>}
      </Card>
    </div>
  </main>;
}
