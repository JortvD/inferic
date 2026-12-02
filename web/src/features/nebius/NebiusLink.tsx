import { link } from "@/components/styles";

export function NebiusLink({ path, children }: { path: string; children: string }) {
  return (
    <a className={link} href={path} target="_blank" rel="noreferrer">
      {children}
    </a>
  );
}
