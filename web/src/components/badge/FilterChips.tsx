import { X } from "lucide-react";
import { cn } from "@/lib/cn";
import { focusRing } from "@/lib/focus";

/** The filters a list applies, each a chip whose button removes it; nothing while no filter is on. */
export function FilterChips<T extends { key: string; label: string }>({
  filters,
  onRemove,
}: {
  filters: readonly T[];
  onRemove: (filter: T) => void;
}) {
  if (filters.length === 0) return null;
  return (
    <div className="flex flex-wrap items-center gap-8 text-14">
      <span className="text-text-2">Filters:</span>
      {filters.map((filter) => (
        <button
          key={filter.key}
          type="button"
          aria-label={`Remove the filter ${filter.label}`}
          onClick={() => {
            onRemove(filter);
          }}
          className={cn(
            "inline-flex items-center gap-6 rounded-pill bg-accent-soft py-4 pr-8 pl-12 text-14 font-semibold text-accent",
            focusRing,
          )}
        >
          {filter.label}
          <X aria-hidden="true" size={14} />
        </button>
      ))}
    </div>
  );
}
