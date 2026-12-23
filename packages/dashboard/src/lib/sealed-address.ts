/** What the daemon puts in place of a sealed value: `REDACTED` in cli/src/native/sealed.rs. */
const REDACTED = "[sealed]";

/** Whether part of `address` is hidden, so opening it would not open that page. */
export function hasSealedPart(address: string): boolean {
  return address.includes(REDACTED);
}
