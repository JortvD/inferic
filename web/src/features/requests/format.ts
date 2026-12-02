const milliseconds = new Intl.NumberFormat(undefined, { maximumFractionDigits: 2 });

export const duration = (value?: number | null) => (value == null ? "—" : milliseconds.format(value) + " ms");
