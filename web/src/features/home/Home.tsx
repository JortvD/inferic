import { Brand } from "./Brand";
import { RequestFlow } from "./RequestFlow";
import { SignInLink } from "./SignInLink";

import "./home.css";

const spotSteps = [
  {
    title: "Set an hourly limit",
    detail:
      "Choose a maximum price per GPU-hour and the regions you allow. Inferic ranks eligible offers by expected performance per dollar. Nebius spot rates and capacity can change as demand changes.",
  },
  {
    title: "Start when requests arrive",
    detail:
      "A request can start a worker and wait while it loads the model. A warm worker can serve immediately. If no eligible GPU is available, requests may wait for capacity or time out.",
  },
  {
    title: "Release the GPU when idle",
    detail:
      "Inferic releases the worker after your configured idle period. You can also set a warm schedule for hours when you expect requests to arrive.",
  },
];

export default function Home() {
  return (
    <div className="home" id="home-top">
      <a
        className="home-skip"
        href="#home-content"
        onClick={() => {
          document.getElementById("home-content")?.focus({ preventScroll: true });
        }}
      >
        Skip to content
      </a>
      <header className="home-header home-wrap">
        <Brand />
        <nav className="home-nav" aria-label="Main navigation">
          <a href="#how-it-works">How it works</a>
          <a href="#architecture">Architecture</a>
        </nav>
        <SignInLink quiet />
      </header>

      <main id="home-content" tabIndex={-1}>
        <section className="home-hero home-wrap" aria-labelledby="home-title">
          <div className="home-intro">
            <h1 id="home-title">
              Run Codex on <span>spot GPUs.</span>
            </h1>
            <p>
              Inferic connects the Codex coding agent to the Qwen model on Nebius spot GPUs. The gateway runs
              on your own host, starts a GPU worker when needed, and helps requests recover if Nebius reclaims
              it.
            </p>
            <div className="home-actions">
              <SignInLink />
              <a className="home-text-link" href="#how-it-works">
                How it works <span aria-hidden="true">↓</span>
              </a>
            </div>
          </div>
          <RequestFlow />
        </section>

        <section className="home-example home-wrap" aria-labelledby="example-title">
          <div className="home-example-panel">
            <h2 id="example-title" className="home-mono">
              Illustrative example <span>Qwen4-35B-A3B-FP8</span>
            </h2>
            <dl className="home-metrics">
              <div>
                <dt>Throughput</dt>
                <dd>
                  3,000 <span>tokens/s</span>
                </dd>
              </div>
              <div>
                <dt>Spot GPU rate</dt>
                <dd>
                  $0.79 <span>per GPU-hour</span>
                </dd>
              </div>
            </dl>
            <p>
              Throughput varies by hardware and workload. Spot rates and availability change. Storage and
              other cloud resources can add charges.
            </p>
          </div>
        </section>

        <section id="how-it-works" className="home-section home-wrap" aria-labelledby="spot-title">
          <div className="home-section-lead">
            <h2 id="spot-title">How spot GPUs work</h2>
            <p>
              Nebius offers GPU capacity at market-driven rates. This can lower the cost of running a model,
              and Nebius can reclaim the GPU when it needs the capacity. Inferic handles worker placement,
              startup, and shutdown so your client can use the same gateway throughout.
            </p>
            <a className="home-text-link" href="https://nebius.com/preemptible-vms">
              Read about Nebius spot GPUs <span aria-hidden="true">↗</span>
            </a>
          </div>
          <ol className="home-steps">
            {spotSteps.map((step, index) => (
              <li key={step.title}>
                <span className="home-step-number home-mono" aria-hidden="true">
                  {String(index + 1).padStart(2, "0")}
                </span>
                <div>
                  <h3>{step.title}</h3>
                  <p>{step.detail}</p>
                </div>
              </li>
            ))}
          </ol>
        </section>

        <section id="architecture" className="home-architecture" aria-labelledby="architecture-title">
          <div className="home-wrap home-section">
            <div className="home-section-lead">
              <h2 id="architecture-title">One endpoint for a changing pool of GPUs</h2>
              <p>
                Run the gateway on your own host and connect your Nebius account. Codex keeps using the same
                Responses API endpoint even when Inferic has to replace the worker behind it.
              </p>
            </div>
            <div className="home-architecture-grid">
              <article>
                <p className="home-mono">
                  <code>POST /v1/responses</code>
                </p>
                <h3>Gateway and streaming</h3>
                <p>
                  The gateway authenticates requests and streams responses as server-sent events. A client can
                  opt in with <code>Inferic-Resume: true</code>, then reconnect with the response ID and the
                  last event it received if its own connection drops.
                </p>
              </article>
              <article>
                <p className="home-mono">vLLM · Qwen4-35B-A3B-FP8</p>
                <h3>Inference on the GPU</h3>
                <p>
                  Inferic launches a Nebius worker with the pinned vLLM runtime and Qwen model. The worker
                  processes the prompt and generates output while the gateway manages the client connection.
                </p>
              </article>
              <article>
                <p className="home-mono">Private Object Storage</p>
                <h3>Checkpoint and recover</h3>
                <p>
                  Inferic saves recovery data in a private bucket. After preemption, a replacement can import
                  compatible GPU state or recompute the prefix from saved request and output data. Recovery
                  depends on available capacity and can pause the stream.
                </p>
              </article>
              <article>
                <p className="home-mono">Operator dashboard</p>
                <h3>See where time and money go</h3>
                <p>
                  Inspect spot offers, worker startup, and request timelines. Track prompt processing and
                  output throughput separately, review estimated costs, and configure price caps, warm hours,
                  and idle timeouts.
                </p>
              </article>
            </div>
          </div>
        </section>

        <section className="home-wrap home-cta" aria-labelledby="home-cta-title">
          <div>
            <h2 id="home-cta-title">Connect Codex to Inferic</h2>
            <p>
              Sign in to an existing Inferic installation and copy the Codex command from the dashboard. If
              you run the installation, connect your Nebius account in Settings first.
            </p>
          </div>
          <SignInLink />
        </section>
      </main>

      <footer className="home-footer home-wrap">
        <Brand />
        <a className="home-text-link" href="#home-top">
          Back to top <span aria-hidden="true">↑</span>
        </a>
      </footer>
    </div>
  );
}
