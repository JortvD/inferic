import { useState } from "react";

const stages = [
  {
    id: "request",
    label: "Start a request",
    status: "Streaming",
    worker: "Worker A",
    detail:
      "Codex sends a request to the gateway. If a worker is already warm, vLLM can start processing it. Otherwise, Inferic finds an eligible GPU and waits for the worker to load Qwen.",
  },
  {
    id: "interrupt",
    label: "Interrupt the worker",
    status: "Waiting for capacity",
    worker: "Worker A interrupted",
    detail:
      "Nebius reclaims the GPU. Inferic looks for a replacement within the price cap. The request can pause while the replacement starts, with recovery data saved in private Object Storage.",
  },
  {
    id: "resume",
    label: "Resume generation",
    status: "Streaming again",
    worker: "Worker B",
    detail:
      "An available replacement loads the saved request and output. It can reuse a compatible GPU checkpoint or recompute the prefix, then continue streaming from where the request paused.",
  },
] as const;

export function RequestFlow() {
  const [stage, setStage] = useState<(typeof stages)[number]>(stages[0]);

  return (
    <section className="home-flow" aria-labelledby="request-flow-title" data-stage={stage.id}>
      <div className="home-flow-header">
        <h2 className="home-mono" id="request-flow-title">
          Request lifecycle
        </h2>
        <span className="home-flow-status" aria-hidden="true">
          {stage.status}
        </span>
      </div>
      <div className="home-flow-map" aria-hidden="true">
        <div className="home-flow-node home-flow-client">
          <span>Client</span>
          <strong>Codex CLI</strong>
        </div>
        <div className="home-flow-line home-flow-link-client">
          <i key={stage.id} />
        </div>
        <div className="home-flow-node home-flow-gateway">
          <span>Self-hosted</span>
          <strong>Inferic gateway</strong>
        </div>
        <div className="home-flow-line home-flow-link-worker">
          <i key={stage.id} />
        </div>
        <div className="home-flow-node home-flow-worker">
          <span>Nebius spot GPU</span>
          <strong>{stage.worker}</strong>
        </div>
        <div className="home-flow-line home-flow-link-storage">
          <i key={stage.id} />
        </div>
        <div className="home-flow-node home-flow-storage">
          <span>Checkpoints</span>
          <strong>Object Storage</strong>
        </div>
      </div>
      <div className="home-flow-controls" role="group" aria-label="Illustrate a request stage">
        {stages.map((step) => (
          <button key={step.id} type="button" aria-pressed={stage === step} onClick={() => setStage(step)}>
            {step.label}
          </button>
        ))}
      </div>
      <p className="home-flow-description" aria-live="polite">
        <span className="sr-only">{stage.status}. </span>
        {stage.detail}
      </p>
    </section>
  );
}
