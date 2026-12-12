/** The words of the chip on a proposal version that changes `fold-checks.toml`. */
export const CHECKS_FILE_CHIP = "Changes fold-checks.toml";

/** The flag is optional on the wire: absent reads as false. */
export function changesChecksFile(
  item: { changes_checks_file?: boolean | null } | null | undefined,
): boolean {
  return item?.changes_checks_file === true;
}
