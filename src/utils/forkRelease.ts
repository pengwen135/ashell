export const FORK_URL = "https://github.com/pengwen135/ashell";

export function isForkLink(value: string): boolean {
  try {
    const url = new URL(value);
    return url.href === FORK_URL || url.href.startsWith(FORK_URL + "/");
  } catch {
    return false;
  }
}

function errorText(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}

export function isCliUnavailable(error: unknown): boolean {
  return errorText(error) === "CLI_RELEASE_UNAVAILABLE";
}

// tauri-plugin-updater 2.14.1 returns ReleaseNotFound for a non-2xx
// endpoint. Transport and signature verification errors remain errors.
export function isManifestUnavailable(error: unknown): boolean {
  const message = errorText(error);
  return message === "Could not fetch a valid release JSON from the remote" ||
    /^missing field `signature`/.test(message) ||
    /^the `(signature|url)` field was not set on the updater response/.test(message) ||
    /^(the platform|None of the fallback platforms) .* in the response `platforms` object$/.test(message);
}

function record(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === "object" && !Array.isArray(value);
}

// Tauri chooses the platform internally. Check every candidate before
// offering an install and leave signature verification to the native plugin.
export function hasForkAssets(manifest: unknown): boolean {
  if (!record(manifest)) return false;
  const assets = manifest.platforms == null ? [manifest] :
    record(manifest.platforms) ? Object.values(manifest.platforms) : [];
  return assets.length > 0 && assets.every(asset => {
    if (!record(asset) || typeof asset.signature !== "string" || !asset.signature.trim() ||
        typeof asset.url !== "string" || !isForkLink(asset.url)) return false;
    const prefix = FORK_URL + "/releases/download/";
    const href = new URL(asset.url).href;
    return href.startsWith(prefix) && /^[^/?#]+\/[^/?#]+$/.test(href.slice(prefix.length));
  });
}
