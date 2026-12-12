import { Chip } from "@/components/badge/Chip";
import { CHECKS_FILE_CHIP, changesChecksFile } from "./checksFile";

/** Marks a proposal version that changes `fold-checks.toml`; it draws nothing when the flag is false or absent. */
export function ChecksFileChip({
  version,
  className,
}: {
  version: { changes_checks_file?: boolean | null } | null | undefined;
  className?: string;
}) {
  return changesChecksFile(version) ? (
    <Chip className={className}>{CHECKS_FILE_CHIP}</Chip>
  ) : null;
}
