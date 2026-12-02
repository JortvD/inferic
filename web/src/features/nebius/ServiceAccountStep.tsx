import { Button } from "@/components/Button";
import { Notice } from "@/components/Notice";
import { muted } from "@/components/styles";

import { Instructions } from "./Instructions";
import { NebiusLink } from "./NebiusLink";

export function ServiceAccountStep({ onNext }: { onNext: () => void }) {
  return (
    <>
      <p className={muted}>
        Create a service account that Inferic can use to discover projects, stage artifacts, and launch
        workers.
      </p>
      <Instructions>
        <li>
          In the <NebiusLink path="https://console.nebius.com/">Nebius console</NebiusLink>, open{" "}
          <strong>Administration → IAM → Create resource → Service account</strong>.
        </li>
        <li>
          Name it <code>inferic</code>, choose a project in your tenant, and click{" "}
          <strong>Create and continue</strong>. You can use an existing service account if it has the
          permissions below.
        </li>
        <li>
          On the <strong>Service accounts</strong> tab, find the account, open its row menu, and select{" "}
          <strong>Add to group</strong>. Choose the group that grants Inferic access to the regions you want
          to use.
        </li>
      </Instructions>
      <Notice title="Permissions to grant">
        <p>
          The account needs to read its tenant's projects and subnets and manage VMs, disks, and spot policies
          in the projects Inferic can use. In the storage project, it also needs to create a bucket and list,
          read, and upload objects, including multipart uploads.
        </p>
        <p>
          The tenant's built-in <code>editors</code> group grants broad resource-management access across all
          projects. Use your organization's approved group if access should be narrower.{" "}
          <NebiusLink path="https://docs.nebius.com/iam/service-accounts/manage#granting-editor-access-to-the-service-account">
            Nebius IAM instructions
          </NebiusLink>
        </p>
      </Notice>
      <Button variant="primary" onClick={onNext}>
        Continue to credentials
      </Button>
    </>
  );
}
