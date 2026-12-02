import type { ReactNode } from "react";

import { Actions } from "@/components/Actions";
import { Button } from "@/components/Button";

export function StepActions({
  back,
  submit,
  disabled,
  children,
}: {
  back: () => void;
  submit: string;
  disabled?: boolean;
  children?: ReactNode;
}) {
  return (
    <Actions>
      <Button onClick={back}>Back</Button>
      <Button type="submit" variant="primary" disabled={disabled}>
        {submit}
      </Button>
      {children}
    </Actions>
  );
}
