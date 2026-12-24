import { useEffect, useState } from "react";
import {
  RiCloudLine,
  RiDashboardLine,
  RiExchangeLine,
  RiGlobalLine,
  RiLockLine,
  RiFileListLine,
  RiHistoryLine,
  RiServerLine,
  RiStackLine,
  type RemixiconComponentType,
} from "@remixicon/react";
import { cx } from "@/utils/cx";

export const SECTIONS: { id: string; label: string; icon: RemixiconComponentType }[] = [
  { id: "overview", label: "Overview", icon: RiDashboardLine },
  { id: "traffic", label: "Traffic", icon: RiExchangeLine },
  { id: "internet", label: "From the internet", icon: RiCloudLine },
  { id: "services", label: "Services", icon: RiStackLine },
  { id: "sessions", label: "Sessions", icon: RiHistoryLine },
  { id: "requests", label: "Requests", icon: RiFileListLine },
  { id: "dns", label: "DNS", icon: RiGlobalLine },
  { id: "system", label: "System", icon: RiServerLine },
  { id: "admin", label: "Admin", icon: RiLockLine },
];

/** The section at the top of the screen, just below the top bar. */
export function useCurrentSection(): string {
  const [current, setCurrent] = useState(SECTIONS[0].id);
  useEffect(() => {
    const mark = () => {
      const line = (document.querySelector("header")?.getBoundingClientRect().bottom ?? 0) + 40;
      let id = SECTIONS[0].id;
      for (const s of SECTIONS) {
        const el = document.getElementById(s.id);
        if (el && el.getBoundingClientRect().top <= line) id = s.id;
      }
      // At the very bottom the last section can't reach the top of the screen. Select it anyway.
      const page = document.documentElement;
      if (window.scrollY > 0 && window.innerHeight + window.scrollY >= page.scrollHeight - 2) id = SECTIONS[SECTIONS.length - 1].id;
      setCurrent(id);
    };
    mark();
    window.addEventListener("scroll", mark, { passive: true });
    window.addEventListener("resize", mark);
    return () => {
      window.removeEventListener("scroll", mark);
      window.removeEventListener("resize", mark);
    };
  }, []);
  return current;
}

/** Board UI's floating sidebar panel and its rows, with links to the sections of this page. */
export function Sidebar({ version }: { version?: string }) {
  const current = useCurrentSection();
  return (
    <aside className="sticky top-3 hidden h-[calc(100dvh-24px)] w-60 shrink-0 flex-col rounded-3xl border border-border-table bg-background-secondary-default p-3 shadow-sidebar lg:flex">
      <a href="#overview" className="flex items-center gap-2.5 px-2 pt-1 pb-5">
        <span className="grid size-9 place-items-center rounded-2lg bg-linear-to-b from-accent-500 to-accent-600 shadow-nav-selected">
          <RiServerLine className="size-5 text-white" aria-hidden />
        </span>
        <span>
          <span className="block text-headline-medium text-text-primary">lancache-rs</span>
          <span className="block text-body-2-regular text-text-secondary">{version ? `version ${version}` : "LAN game cache"}</span>
        </span>
      </a>
      <nav aria-label="Sections" className="flex flex-col gap-1">
        {SECTIONS.map(({ id, label, icon: Icon }) => {
          const selected = id === current;
          return (
            <a
              key={id}
              href={`#${id}`}
              aria-current={selected ? "true" : undefined}
              className={cx(
                "flex items-center gap-2 rounded-2lg p-2 text-body-medium outline-none transition-colors duration-150",
                "focus-visible:ring-2 focus-visible:ring-border-focus-ring",
                selected
                  ? "bg-linear-to-b from-accent-500 to-accent-600 text-white shadow-nav-selected"
                  : "text-text-secondary hover:bg-background-secondary-hover",
              )}
            >
              <Icon className={cx("size-5 shrink-0", selected ? "text-white" : "text-foreground-icon-secondary")} aria-hidden />
              {label}
            </a>
          );
        })}
      </nav>
    </aside>
  );
}
