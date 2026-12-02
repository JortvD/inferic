import { Actions } from "@/components/Actions";
import { Button } from "@/components/Button";
import { Field } from "@/components/Field";
import { Input } from "@/components/Input";
import { muted } from "@/components/styles";

import { Instructions } from "./Instructions";
import { NebiusLink } from "./NebiusLink";
import { StepActions } from "./StepActions";
import type { useNebiusSetup } from "./useNebiusSetup";

interface CredentialsStepProps {
  draft: ReturnType<typeof useNebiusSetup>["credentials"];
  working: boolean;
  onBack: () => void;
}

export function CredentialsStep({ draft, working, onBack }: CredentialsStepProps) {
  const {
    file,
    setFile,
    accountId,
    setAccountId,
    publicKeyId,
    setPublicKeyId,
    keyPair,
    useFile,
    anchor,
    setAnchor,
    toggleSource,
    connect,
    generatePublicKey,
  } = draft;
  return (
    <form
      onSubmit={(event) => {
        event.preventDefault();
        void connect();
      }}
    >
      <fieldset className="min-w-0 space-y-4" disabled={working}>
        {useFile ? (
          <>
            <p className={muted}>Choose an existing Nebius authorized-key credentials JSON file.</p>
            <Field label="Authorized-key credentials JSON" hint={file && "Selected " + file.name}>
              <Input
                className="w-full file:mr-2 file:font-semibold file:text-accent"
                type="file"
                accept=".json,application/json"
                onChange={(event) => setFile(event.target.files?.[0] ?? null)}
                required={!file}
              />
            </Field>
          </>
        ) : (
          <>
            <p className={muted}>
              Generate a key pair in this browser, then register the public key in Nebius. Inferic keeps the
              private key in this tab until you connect your service account.
            </p>
            <Instructions>
              <li>
                <Actions>
                  <Button onClick={() => void generatePublicKey()}>
                    {keyPair ? "Download public key again" : "Generate and download public key"}
                  </Button>
                  {keyPair && (
                    <span className="text-xs text-slate-600" role="status">
                      Downloaded as <code>inferic-public.pem</code>.
                    </span>
                  )}
                </Actions>
              </li>
              <li>
                In the <NebiusLink path="https://console.nebius.com/">Nebius console</NebiusLink>, open{" "}
                <strong>Administration → IAM → Service accounts</strong>. Select your account, copy its{" "}
                <strong>Service account ID</strong>, and open <strong>Authorized keys</strong>.
              </li>
              <li>
                Click <strong>Upload authorized key → Attach file</strong>, select{" "}
                <code>inferic-public.pem</code>, and click <strong>Upload key</strong>. Copy the new key's ID
                from the <strong>Authorized keys</strong> tab.{" "}
                <NebiusLink path="https://docs.nebius.com/iam/service-accounts/authorized-keys#uploading-the-public-key">
                  Nebius upload instructions
                </NebiusLink>
              </li>
            </Instructions>
            <div className="grid gap-4 sm:grid-cols-2">
              <Field label="Service account ID">
                <Input
                  value={accountId}
                  onChange={(event) => setAccountId(event.target.value)}
                  placeholder="serviceaccount-…"
                  pattern={"serviceaccount-[a-z0-9\\-]+"}
                  required
                />
              </Field>
              <Field label="Authorized key ID">
                <Input
                  value={publicKeyId}
                  onChange={(event) => setPublicKeyId(event.target.value)}
                  placeholder="publickey-…"
                  pattern={"publickey-[a-z0-9\\-]+"}
                  required
                />
              </Field>
            </div>
          </>
        )}
        <div className="rounded-lg bg-slate-50 p-3 ring-1 ring-inset ring-slate-200">
          <Field
            label="Discovery project ID"
            hint={
              <>
                In the project selector, open a project row's menu and choose <strong>Copy project ID</strong>
                . Use a project the account can read. Inferic uses it to find the tenant, then lists the
                tenant's projects.
              </>
            }
          >
            <Input
              value={anchor}
              onChange={(event) => setAnchor(event.target.value)}
              placeholder="project-…"
            />
          </Field>
        </div>
        <StepActions back={onBack} submit="Find my projects" disabled={!useFile && !keyPair}>
          <Button variant="plain" onClick={toggleSource}>
            {useFile ? "Generate a public key instead" : "Use an existing credentials JSON"}
          </Button>
        </StepActions>
      </fieldset>
    </form>
  );
}
