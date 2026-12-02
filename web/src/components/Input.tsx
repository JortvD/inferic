import type { ComponentPropsWithRef } from "react";

import { control } from "./styles";

export function Input({ className = "", ...props }: ComponentPropsWithRef<"input">) {
  return <input className={control + " " + className} {...props} />;
}
