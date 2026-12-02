import { useState } from "react";

import { Button } from "@/components/Button";
import { Card } from "@/components/Card";
import { Field } from "@/components/Field";
import { Input } from "@/components/Input";
import { Notice } from "@/components/Notice";
import { link, muted } from "@/components/styles";
import { errorMessage, post } from "@/lib/api";

import { afterLogin } from "./session";

export function SignIn({ signup = false }: { signup?: boolean }) {
  const token = signup ? new URLSearchParams(window.location.hash.slice(1)).get("invite") : null;
  const [error, setError] = useState("");
  const [working, setWorking] = useState(false);

  async function signIn(fields: FormData) {
    setWorking(true);
    setError("");
    try {
      await post(signup ? "/api/auth/signup" : "/api/auth/login", {
        username: fields.get("username"),
        password: fields.get("password"),
        ...(signup ? { token } : {}),
      });
      window.location.replace(signup ? "/keys" : afterLogin());
    } catch (error) {
      setError(errorMessage(error));
      setWorking(false);
    }
  }

  return (
    <main className="mx-auto flex min-h-dvh w-full max-w-[28rem] items-center px-5 py-10">
      <div className="w-full space-y-5">
        <div className="flex items-center gap-3">
          <span
            aria-hidden="true"
            className="grid size-9 place-items-center rounded-lg bg-slate-950 font-mono text-lg text-white"
          >
            I
          </span>
          <span className="text-xl font-semibold tracking-tight">Inferic</span>
        </div>
        <Card>
          <h1 className="text-2xl font-semibold tracking-tight">
            {signup ? "Create your account" : "Sign in"}
          </h1>
          {signup && !token ? (
            <div className="mt-4 space-y-3">
              <Notice tone="error">Open the invitation link to create an account.</Notice>
              <a className={link} href="/login">
                Go to sign in
              </a>
            </div>
          ) : (
            <form
              className="mt-5 space-y-4"
              onSubmit={(event) => {
                event.preventDefault();
                void signIn(new FormData(event.currentTarget));
              }}
            >
              <Field label="Username">
                <Input
                  required
                  name="username"
                  autoComplete="username"
                  autoCapitalize="none"
                  spellCheck={false}
                  minLength={signup ? 3 : undefined}
                  maxLength={40}
                  className="w-full"
                />
              </Field>
              <Field label="Password" hint={signup ? "Use at least 12 characters." : undefined}>
                <Input
                  required
                  type="password"
                  name="password"
                  autoComplete={signup ? "new-password" : "current-password"}
                  minLength={signup ? 12 : undefined}
                  maxLength={256}
                  className="w-full"
                />
              </Field>
              {error && <Notice tone="error">{error}</Notice>}
              <Button type="submit" variant="primary" disabled={working} className="w-full">
                {working ? "Working…" : signup ? "Create account" : "Sign in"}
              </Button>
              {signup && (
                <p className={muted}>
                  Already have an account?{" "}
                  <a className={link} href="/login">
                    Sign in
                  </a>
                </p>
              )}
            </form>
          )}
        </Card>
      </div>
    </main>
  );
}
