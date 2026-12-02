import { useSyncExternalStore } from "react";

const change = "inferic-location-change";

function subscribe(listener: () => void) {
  window.addEventListener(change, listener);
  window.addEventListener("popstate", listener);
  window.addEventListener("hashchange", listener);
  return () => {
    window.removeEventListener(change, listener);
    window.removeEventListener("popstate", listener);
    window.removeEventListener("hashchange", listener);
  };
}

export function useLocation() {
  const href = useSyncExternalStore(subscribe, () => window.location.href);
  return new URL(href);
}

export function isDashboardPath(path: string) {
  return /^\/(?:requests\/?|keys\/?|workers(?:\/[^/]+)?\/?|settings(?:\/benchmarks\/[^/]+)?\/?|benchmarks(?:\/[^/]+)?\/?|)$/.test(
    path,
  );
}

let stopAnchor: (() => void) | undefined;

export function scrollToLocation() {
  stopAnchor?.();
  const hash = window.location.hash;
  if (!hash) return;
  let id: string;
  try {
    id = decodeURIComponent(hash.slice(1));
  } catch {
    return;
  }
  const reveal = () => {
    const target = document.getElementById(id);
    target?.scrollIntoView();
    return !!target;
  };
  if (reveal()) return;
  const observer = new MutationObserver(() => {
    if (reveal()) stop();
  });
  const timer = window.setTimeout(() => stop(), 5000);
  function stop() {
    observer.disconnect();
    window.clearTimeout(timer);
    stopAnchor = undefined;
  }
  stopAnchor = stop;
  observer.observe(document.body, { childList: true, subtree: true });
}

export function navigate(href: string, { replace = false, scroll = true } = {}) {
  const url = new URL(href, window.location.href);
  if (url.href !== window.location.href) {
    if (replace) window.history.replaceState(null, "", url);
    else window.history.pushState(null, "", url);
    window.dispatchEvent(new Event(change));
  }
  if (url.hash) scrollToLocation();
  else {
    stopAnchor?.();
    if (scroll) window.scrollTo(0, 0);
  }
}

export function followDashboardLink(event: MouseEvent) {
  if (
    event.defaultPrevented ||
    event.button !== 0 ||
    event.metaKey ||
    event.ctrlKey ||
    event.shiftKey ||
    event.altKey ||
    !(event.target instanceof Element)
  )
    return;
  const link = event.target.closest("a[href]");
  if (
    !(link instanceof HTMLAnchorElement) ||
    (link.target && link.target !== "_self") ||
    link.hasAttribute("download")
  )
    return;
  const url = new URL(link.href);
  if (url.origin !== window.location.origin || !isDashboardPath(url.pathname)) return;
  event.preventDefault();
  navigate(url.href);
}
