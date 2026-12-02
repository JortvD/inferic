import type { ReactNode } from "react";

import { container } from "./styles";

export function Page({ children, wide = false }: { children: ReactNode; wide?: boolean }) {
  return (
    <main
      className={
        (wide ? "mx-auto w-full max-w-[96rem] px-4 sm:px-7 lg:px-10" : container) + " space-y-5 py-6 sm:py-8"
      }
    >
      {children}
    </main>
  );
}
