import { ChevronDown, ScrollText } from "lucide-react";
import { useState } from "react";
import type { Diagnostic } from "../../../../shared/protocol";
import { useTranslation } from "../../i18n";

export function Diagnostics({ entries }: { entries?: readonly Diagnostic[] }) {
  return entries?.length ? <DiagnosticTail entries={entries} /> : null;
}

function DiagnosticTail({ entries }: { entries: readonly Diagnostic[] }) {
  const { t } = useTranslation("app");
  const [open, setOpen] = useState(false);

  return (
    <div className="sidebar-details diagnostics">
      <button type="button" aria-expanded={open} onClick={() => setOpen(!open)}>
        <ScrollText size={13} /> {t("diagnostics", { count: entries.length })} <ChevronDown size={12} />
      </button>
      {open && <ol>
        {entries.map(({ source, text, truncated }, index) => (
          <li key={index}>
            <strong>{source === "mcp" ? "MCP" : t("agent")}</strong>
            {truncated && <small> · {t("diagnosticTruncated")}</small>}
            <pre dir="auto">{text}</pre>
          </li>
        ))}
      </ol>}
    </div>
  );
}
