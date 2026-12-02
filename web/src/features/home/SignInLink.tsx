export function SignInLink({ quiet = false }: { quiet?: boolean }) {
  return (
    <a className={quiet ? "home-button home-button-quiet" : "home-button"} href="/login">
      Sign in <span aria-hidden="true">↗</span>
    </a>
  );
}
