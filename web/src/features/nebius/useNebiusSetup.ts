import { useState } from "react";

import { errorMessage, post, readJson } from "@/lib/api";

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
  const [working, setWorking] = useState(false);
  const [editing, setEditing] = useState(false);
  const [error, setError] = useState("");
  const [checking, setChecking] = useState(false);
  const [gatewayCheck, setGatewayCheck] = useState<GatewayResult | null>(null);
  const [checkError, setCheckError] = useState("");

  const active = artifactReady || (!editing && (configured || step === 4 || (busy && !working))) ? 4 : step;
  function goTo(next: SetupStep) {
    setError("");
    setStep(next);
  }

  async function generatePublicKey() {
    setWorking(true);
    setError("");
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
      setError("Could not generate the key. Open Inferic on localhost or over HTTPS and try again.");
    } finally {
      setWorking(false);
    }
  }

  function clearCredentials() {
    setCredentials("");
    setFile(null);
    setKeyPair(null);
    setPublicKeyId("");
    setAccess("");
    setSecret("");
  }

  async function connect() {
    setWorking(true);
    setError("");
    try {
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
      const response = await post("/api/install/projects", {
        credentials: input,
        anchor_project: anchor.trim(),
      });
      const result = await readJson<Discovery>(response);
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
    } catch (error) {
      setError(errorMessage(error));
    } finally {
      setWorking(false);
    }
  }

  async function install() {
    if (!discovery || !credentials) return;
    setWorking(true);
    setError("");
    try {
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
    } catch (error) {
      setError(errorMessage(error));
    } finally {
      setWorking(false);
    }
  }

  async function retry() {
    setWorking(true);
    setError("");
    try {
      await post("/api/install/retry", {});
      await refresh();
    } catch (error) {
      setError(errorMessage(error));
    } finally {
      setWorking(false);
    }
  }

  async function checkGateway() {
    setChecking(true);
    setGatewayCheck(null);
    setCheckError("");
    try {
      const response = await post("/api/install/check-gateway", {});
      setGatewayCheck(await readJson<GatewayResult>(response));
    } catch (error) {
      setCheckError(errorMessage(error));
    } finally {
      setChecking(false);
    }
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
        setError("");
      },
      connect,
      generatePublicKey,
    },
    storage: { bucket, setBucket, access, setAccess, secret, setSecret, discovery },
    review: { cap, setCap, checkError, checking, gatewayCheck, checkGateway, projectLabel, install },
  };
}
