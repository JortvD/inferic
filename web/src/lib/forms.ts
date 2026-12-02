export function formText(form: FormData, name: string) {
  const value = form.get(name);
  return typeof value === "string" ? value : "";
}

export function formQuery(form: FormData, names: readonly string[]) {
  const query = new URLSearchParams();
  for (const name of names) {
    const value = formText(form, name).trim();
    if (value) query.set(name, value);
  }
  return query;
}

export function validateStartDates(filters: URLSearchParams) {
  const from = filters.get("started_from");
  const to = filters.get("started_to");
  return from && to && from > to ? "The end date must be on or after the start date." : "";
}
