export const pageSizes = [10, 25, 50, 100];

export const defaultPageSize = 25;

export function readPage(params: URLSearchParams) {
  const page = Number(params.get("page"));
  const size = Number(params.get("page_size"));
  return {
    page: Number.isSafeInteger(page) && page > 0 && page <= 0xffffffff ? page : 1,
    pageSize: pageSizes.includes(size) ? size : defaultPageSize,
  };
}
