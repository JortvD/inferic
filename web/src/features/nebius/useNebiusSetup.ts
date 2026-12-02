import { useState } from "react";

import { useAsyncAction } from "@/hooks/useAsyncAction";
import { post, postJson } from "@/lib/api";

import { downloadPublicKey, pem } from "./credentials";
import type { Discovery, GatewayResult, SetupStep } from "./types";

interface SetupOptions {
  busy: boolean;
  configured: boolean;
  bucketProject: string | null;
  artifactReady: boolean;
  refresh: () => Promise<void>;
}

export function useNebiusSetup({ busy, configured, bucketProject, artifactReady, refresh }: SetupOptions) {
  const [step, setStep] = useState<SetupStep>(0);
  const [file, setFile] = useState<File | null>(null);
  const [accountId, setAccountId] = useState("");
  const [publicKeyId, setPublicKeyId] = useState("");
  const [keyPair, setKeyPair] = useState<CryptoKeyPair | null>(null);
  const [useFile, setUseFile] = useState(false);
  const [credentials, setCredentials] = useState("");
  const [anchor, setAnchor] = useState("");
  const [discovery, setDiscovery] = useState<Discovery | null>(null);
  const [bucket, setBucket] = useState("");
  const [access, setAccess] = useState("");
  const [secret, setSecret] = useState("");
  const [cap, setCap] = useState("");
  const [editing, setEditing] = useState(false);
  const [gatewayCheck, setGatewayCheck] = useState<GatewayResult | null>(null);
  const { pending: working, error, run, clearError } = useAsyncAction();
  const { pending: checking, error: checkError, run: runGatewayCheck } = useAsyncAction();

  const active = artifactReady || (!editing && (configured || step === 4 || (busy && !working))) ? 4 : step;
  function goTo(next: SetupStep) {
    clearError();
    setStep(next);
  }

  function generatePublicKey() {
    return run(async () => {
      try {
        const pair =
          keyPair ??
          (await window.crypto.subtle.generateKey(
            {
              name: "RSASSA-PKCS1-v1_5",
              modulusLength: 4096,
              publicExponent: new Uint8Array([1, 0, 1]),
              hash: "SHA-256",
            },
            true,
            ["sign", "verify"],
          ));
        const publicKey = await window.crypto.subtle.exportKey("spki", pair.publicKey);
        setKeyPair(pair);
        downloadPublicKey(pem(publicKey, "PUBLIC KEY"));
      } catch {
        throw new Error("Could not generate the key. Open Inferic on localhost or over HTTPS and try again.");
      }
    });
  }

  function clearCredentials() {
    setCredentials("");
    setFile(null);
    setKeyPair(null);
    setPublicKeyId("");
    setAccess("");
    setSecret("");
  }

  function connect() {
    return run(async () => {
      let input: string;
      if (useFile && file) {
        input = await file.text();
      } else if (!useFile && keyPair) {
        const privateKey = await window.crypto.subtle.exportKey("pkcs8", keyPair.privateKey);
        input = JSON.stringify({
          "subject-credentials": {
            type: "JWT",
            alg: "RS256",
            "private-key": pem(privateKey, "PRIVATE KEY"),
            kid: publicKeyId.trim(),
            iss: accountId.trim(),
            sub: accountId.trim(),
          },
        });
      } else {
        return;
      }
      const result = await postJson<Discovery>("/api/install/projects", {
        credentials: input,
        anchor_project: anchor.trim(),
      });
      setDiscovery(result);
      setCredentials(input);
      if (discovery?.service_account_id !== result.service_account_id) {
        setAccess("");
        setSecret("");
      }
      const preferred = bucket || result.anchor_project;
      setBucket(
        bucketProject ??
          (result.projects.some((project) => project.id === preferred)
            ? preferred
            : (result.projects[0]?.id ?? "")),
      );
      goTo(2);
    });
  }

  function install() {
    return run(async () => {
      if (!discovery || !credentials) return;
      await post("/api/install", {
        credentials,
        anchor_project: discovery.anchor_project,
        bucket_project: bucket,
        s3_access_key: access.trim(),
        s3_secret_key: secret.trim(),
        max_gpu_hour_cents: Math.round(Number(cap) * 100),
      });
      clearCredentials();
      setEditing(false);
      goTo(4);
      await refresh();
    });
  }

  function retry() {
    return run(async () => {
      await post("/api/install/retry", {});
      await refresh();
    });
  }

  function checkGateway() {
    return runGatewayCheck(async () => {
      setGatewayCheck(null);
      setGatewayCheck(await postJson<GatewayResult>("/api/install/check-gateway", {}));
    });
  }

  const storageProject = discovery?.projects.find((project) => project.id === bucket);
  const projectLabel = storageProject
    ? [storageProject.name || storageProject.id, storageProject.region].join(" · ")
    : bucket;
  const canStartStaging = !busy && configured && !artifactReady;

  return {
    active,
    edit: () => {
      setEditing(true);
      goTo(1);
    },
    editing,
    error,
    goTo,
    retry,
    working,
    canStartStaging,
    cancelEdit: () => {
      setEditing(false);
      clearCredentials();
      goTo(4);
    },
    credentials: {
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
      toggleSource: () => {
        setUseFile(!useFile);
        clearError();
      },
      connect,
      generatePublicKey,
    },
    storage: { bucket, setBucket, access, setAccess, secret, setSecret, discovery },
    review: { cap, setCap, checkError, checking, gatewayCheck, checkGateway, projectLabel, install },
  };
}
