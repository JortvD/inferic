import { Field } from "@/components/Field";
import { Input } from "@/components/Input";
import { Notice } from "@/components/Notice";
import { Select } from "@/components/Select";

import { Instructions } from "./Instructions";
import { NebiusLink } from "./NebiusLink";
import { StepActions } from "./StepActions";
import type { Discovery } from "./types";
import type { useNebiusSetup } from "./useNebiusSetup";

interface ObjectStorageStepProps {
  discovery: Discovery;
  bucketProject: string | null;
  draft: ReturnType<typeof useNebiusSetup>["storage"];
  onBack: () => void;
  onNext: () => void;
}

export function ObjectStorageStep({
  draft,
  discovery,
  bucketProject,
  onBack,
  onNext,
}: ObjectStorageStepProps) {
  const { bucket, setBucket, access, setAccess, secret, setSecret } = draft;
  return (
    <form
      className="space-y-4"
      onSubmit={(event) => {
        event.preventDefault();
        onNext();
      }}
    >
      <Notice tone="success">
        Connected. Inferic found {discovery.projects.length}{" "}
        {discovery.projects.length === 1 ? "project" : "projects"} in the tenant. It compares eligible spot
        GPUs across those projects when you send a request.
      </Notice>
      <Field
        label="Object Storage project"
        hint={
          bucketProject
            ? "This installation already has an assigned storage project."
            : "Inferic creates the private checkpoint bucket in this project."
        }
      >
        <Select
          value={bucket}
          onChange={(event) => setBucket(event.target.value)}
          required
          disabled={Boolean(bucketProject)}
        >
          {discovery.projects.map((project) => (
            <option key={project.id} value={project.id}>
              {project.name || project.id} · {project.region}
            </option>
          ))}
        </Select>
      </Field>
      <Instructions>
        <li>
          In the <NebiusLink path="https://console.nebius.com/">Nebius console</NebiusLink>, open{" "}
          <strong>Administration → IAM → Service accounts</strong> and select{" "}
          <code>{discovery.service_account_id}</code>.
        </li>
        <li>
          Under <strong>Access keys</strong>, select <strong>Create access key</strong>. Give the key a
          description like <code>Inferic artifact storage</code>.
        </li>
        <li>
          Copy the <strong>AWS access key ID</strong> and <strong>secret access key</strong> into the fields
          below before closing the dialog.{" "}
          <NebiusLink path="https://dev.nebius.com/cookbook/document-search-serverless-job">
            Nebius Object Storage setup example
          </NebiusLink>
        </li>
      </Instructions>
      <div className="grid gap-4 sm:grid-cols-2">
        <Field label="Object Storage access key ID">
          <Input
            value={access}
            onChange={(event) => setAccess(event.target.value)}
            autoComplete="off"
            required
          />
        </Field>
        <Field label="Object Storage secret access key">
          <Input
            value={secret}
            onChange={(event) => setSecret(event.target.value)}
            type="password"
            autoComplete="new-password"
            required
          />
        </Field>
      </div>
      <StepActions
        back={onBack}
        submit="Review setup"
        disabled={!discovery.projects.some((project) => project.id === bucket)}
      />
    </form>
  );
}
