export function pem(buffer: ArrayBuffer, label: string) {
  const base64 = btoa(String.fromCharCode(...new Uint8Array(buffer)));
  return [
    "-----BEGIN " + label + "-----",
    ...(base64.match(/.{1,64}/g) ?? []),
    "-----END " + label + "-----",
    "",
  ].join("\n");
}

export function downloadPublicKey(contents: string) {
  const url = URL.createObjectURL(new Blob([contents], { type: "application/x-pem-file" }));
  const link = document.createElement("a");
  link.href = url;
  link.download = "inferic-public.pem";
  link.click();
  window.setTimeout(() => URL.revokeObjectURL(url), 30_000);
}
