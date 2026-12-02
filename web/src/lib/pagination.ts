export const pageSizes = [10, 25, 50, 100];

const defaultPageSize = 25;

export function readPage(params: URLSearchParams) {
  const page = Number(params.get("page"));
  const size = Number(params.get("page_size"));
  return {
    page: Number.isSafeInteger(page) && page > 0 && page <= 0xffffffff ? page : 1,
    pageSize: pageSizes.includes(size) ? size : defaultPageSize,
  };
}

export function pickQuery(source: URLSearchParams, names: readonly string[]) {
  const query = new URLSearchParams();
  for (const name of names) {
    const value = source.get(name);
    if (value) query.set(name, value);
  }
  return query;
}

export function pageUrl(path: string, filters: URLSearchParams, pageSize: number, page = 1) {
  const query = new URLSearchParams(filters);
  if (page > 1) query.set("page", String(page));
  if (pageSize !== defaultPageSize) query.set("page_size", String(pageSize));
  return query.size ? `${path}?${query}` : path;
}
