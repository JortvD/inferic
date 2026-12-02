import { Button } from "@/components/Button";
import { Notice } from "@/components/Notice";
import { muted } from "@/components/styles";
import { useClipboard } from "@/hooks/useClipboard";

export function StagingFailure({ failure }: { failure: string }) {
  const { copy, status } = useClipboard();
  return (
    <div className="space-y-2">
      <Notice tone="error">
        <p className="whitespace-pre-line">{failure}</p>
      </Notice>
      {navigator.clipboard && (
        <Button
          onClick={() => {
            void copy(failure);
          }}
        >
          {status === "copied" ? "Copied" : "Copy error details"}
        </Button>
      )}
      {status === "failed" && (
        <p className={muted} role="status">
          Could not copy the error details.
        </p>
      )}
    </div>
  );
}
