import type { ComponentProps, ReactNode } from "react";
import { RiArrowDownSLine } from "@remixicon/react";
import { cx } from "@/utils/cx";

const focus = "outline-none focus-visible:ring-2 focus-visible:ring-border-focus-ring";
const box = "rounded-2lg border border-separator-border text-body-medium text-text-primary";

export function Input({ className, ...props }: ComponentProps<"input">) {
  return <input className={cx(box, focus, "h-10 w-full bg-background-primary-default px-3 disabled:opacity-60", className)} {...props} />;
}

/** The browser's own drop-down list, so it also works well on phones. */
export function Select({ className, onChange, children, ...props }: Omit<ComponentProps<"select">, "onChange"> & { onChange: (value: string) => void }) {
  return (
    <span className="relative inline-flex min-w-0">
      <select
        className={cx(box, focus, "w-full cursor-pointer appearance-none ps-3 pe-9 [&>option]:bg-background-secondary-default", className)}
        onChange={(e) => onChange(e.target.value)}
        {...props}
      >
        {children}
      </select>
      <RiArrowDownSLine className="pointer-events-none absolute end-2.5 top-1/2 size-4 -translate-y-1/2 text-foreground-icon-secondary" aria-hidden />
    </span>
  );
}

export function Button({ primary, className, ...props }: ComponentProps<"button"> & { primary?: boolean }) {
  return (
    <button
      type="button"
      className={cx(
        "inline-flex h-10 cursor-pointer items-center justify-center gap-1.5 rounded-2lg px-4 text-body-medium disabled:cursor-default disabled:opacity-60",
        focus,
        primary
          ? "bg-linear-to-b from-accent-500 to-accent-600 text-white"
          : "border border-separator-border text-text-primary enabled:hover:bg-background-secondary-hover",
        className,
      )}
      {...props}
    />
  );
}

export function Field({ id, label, help, children }: { id: string; label: string; help?: ReactNode; children: ReactNode }) {
  return (
    <div className="flex min-w-0 flex-col gap-1.5">
      <label htmlFor={id} className="text-body-medium text-text-primary">
        {label}
      </label>
      {children}
      {help && (
        <p id={`${id}-help`} className="text-body-2-regular text-text-secondary">
          {help}
        </p>
      )}
    </div>
  );
}

export function Notice({ tone, children }: { tone: "error" | "warning" | "ok"; children: ReactNode }) {
  const colors = {
    error: "bg-status-rose-background text-status-rose-text",
    warning: "bg-status-yellow-background text-status-yellow-text",
    ok: "bg-status-lime-background text-status-lime-text",
  };
  return (
    <p role={tone === "error" ? "alert" : "status"} className={cx("rounded-2lg px-3 py-2 text-body-medium wrap-anywhere", colors[tone])}>
      {children}
    </p>
  );
}
