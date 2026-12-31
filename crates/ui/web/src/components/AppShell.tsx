import { useRouter, useRouterState } from "@tanstack/react-router";
import { Menu } from "lucide-react";
import { type ReactNode, useEffect, useRef, useState } from "react";

import { useCurrentNamespace } from "../util/namespace";
import { ResourceDrawer } from "./drawer/ResourceDrawer";
import { sectionFor } from "./nav";
import { GlobalProblemBanner } from "./ProblemBanner";
import { Toaster } from "./toast/Toaster";
import { Sidebar } from "./shell/Sidebar";

export { ThemeSwitch } from "./shell/ThemeSwitch";

export interface AppShellProps {
  children: ReactNode;
}

/**
 * The console's frame: a sidebar and the page. There is no header bar — the
 * page title (the section and its scope, the one `h1`) opens the content.
 * Below 900px the sidebar is a drawer behind a compact bar.
 */
export function AppShell({ children }: AppShellProps) {
  const pathname = useRouterState({ select: (state) => state.location.pathname });
  const namespace = useCurrentNamespace();
  const section = sectionFor(pathname);
  const router = useRouter();
  const [navOpen, setNavOpen] = useState(false);
  const menu = useRef<HTMLButtonElement>(null);
  // Any navigation closes the drawer, and it stays closed. It used to be
  // "open on the address it was opened on", which closed it on the way out
  // and opened it again on Back, over the page the reader came back to see.
  useEffect(
    () =>
      router.subscribe("onBeforeNavigate", () => {
        setNavOpen(false);
      }),
    [router],
  );
  // While open: Escape closes it and puts focus back on the button that
  // opened it, so a keyboard user is never left inside a hidden panel; a tap
  // anywhere outside it closes it; and so does a link inside it — choosing
  // the section already on screen navigates nowhere, and must still close it.
  useEffect(() => {
    if (!navOpen) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      setNavOpen(false);
      menu.current?.focus();
    };
    const onClick = (event: MouseEvent) => {
      const target = event.target instanceof Element ? event.target : null;
      if (target === null || menu.current?.contains(target) === true) return;
      const inside = target.closest("#sidebar") !== null;
      if (!inside || target.closest("#sidebar a[href]") !== null) setNavOpen(false);
    };
    document.addEventListener("keydown", onKey);
    document.addEventListener("click", onClick);
    return () => {
      document.removeEventListener("keydown", onKey);
      document.removeEventListener("click", onClick);
    };
  }, [navOpen]);
  // The tab says where it is: "Snapshots · media · Kopiur". One place for
  // every route, the same section and scope the page's `h1` shows.
  const scope = namespace ?? "all namespaces";
  useEffect(() => {
    document.title = `${section.label} · ${scope} · Kopiur`;
  }, [section.label, scope]);
  return (
    <div className="shell" data-nav-open={navOpen ? "true" : undefined}>
      <SkipLink />
      <div className="mobile-bar">
        <button
          type="button"
          ref={menu}
          className="mobile-bar__menu"
          aria-controls="sidebar"
          aria-expanded={navOpen}
          onClick={() => {
            setNavOpen(!navOpen);
          }}
        >
          <Menu size={18} strokeWidth={2} aria-hidden="true" />
          <span className="visually-hidden">Navigation</span>
        </button>
        <span className="mobile-bar__brand">kopiur</span>
      </div>
      <Sidebar namespace={namespace} />
      <main className="main" id="main" tabIndex={-1}>
        <GlobalProblemBanner />
        <div className="page-head">
          <h1 className="page-title">
            <span>{section.label}</span>
            <span className="page-title__scope">{scope}</span>
          </h1>
        </div>
        <div className="content">{children}</div>
      </main>
      <ResourceDrawer />
      <Toaster />
    </div>
  );
}

function SkipLink() {
  return (
    <a
      href="#main"
      className="skip-link"
      onClick={(event) => {
        const main = document.getElementById("main");
        if (main === null) {
          return;
        }
        event.preventDefault();
        // focus() scrolls the target into view on its own.
        main.focus();
      }}
    >
      Skip to content
    </a>
  );
}
