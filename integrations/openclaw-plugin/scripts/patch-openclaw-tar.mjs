import { readFile, realpath, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { join } from "node:path";

// Only patch the private, pinned development installation. Never resolve a
// copy from the host application's package tree.
const openclaw = new URL("../node_modules/openclaw/package.json", import.meta.url);
const checkout = await realpath(new URL("..", import.meta.url));
if (await realpath(openclaw) !== join(checkout, "node_modules", "openclaw", "package.json")) {
  throw new Error("The archive patch requires a local OpenClaw installation from npm ci.");
}
const version = JSON.parse(await readFile(openclaw, "utf8")).version;
if (version !== "2026.10.10") {
  throw new Error(`Review the Tar compatibility patch for OpenClaw ${version}`);
}
const requireFromOpenClaw = createRequire(openclaw);
const tar = JSON.parse(await readFile(requireFromOpenClaw.resolve("tar/package.json"), "utf8"));
if (tar.version !== "8.0.2") {
  throw new Error(`The archive patch requires the development lockfile's Tar 8.0.2. Found ${tar.version}.`);
}

const worker = new URL("dist/worker-bundle-archive-CrciIVDQ.mjs", openclaw);
const backup = new URL("dist/backup-verify-c4SyepUp.mjs", openclaw);

function replaceOnce(source, original, replacement) {
  if (source.includes(replacement)) return source;
  const start = source.indexOf(original);
  if (start === -1 || start !== source.lastIndexOf(original)) {
    throw new Error("OpenClaw's archive code changed. Review the Tar compatibility patch.");
  }
  return source.replace(original, () => replacement);
}

// Tar 8 awaits onEntry and gives it a web stream. Callback errors stop listing.
const readManifest = `async function readWorkerBundleArchiveManifest(tarballPath, limits) {
	const manifest = [];
	const paths = new Set();
	let expandedBytes = 0;
	await tar.list({
		file: tarballPath,
		strict: true,
		maxDepth: MAX_ARCHIVE_DEPTH,
		maxDecompressionRatio: MAX_DECOMPRESSION_RATIO,
		async onEntry(entry) {
			const entryPath = requireArchivePath(entry.path);
			if (paths.has(entryPath)) throw new Error(\`Duplicate worker bundle archive path: \${entryPath}\`);
			paths.add(entryPath);
			if (paths.size > limits.maxEntries) throw new Error("Worker bundle archive exceeds its entry limit");
			if (!Number.isSafeInteger(entry.size) || entry.size < 0) throw new Error(\`Invalid worker bundle archive size: \${entryPath}\`);
			expandedBytes += entry.size;
			if (!Number.isSafeInteger(expandedBytes) || expandedBytes > limits.maxExpandedBytes) throw new Error("Worker bundle archive exceeds its expanded byte limit");
			if (entry.type !== "File" || entry.mode === undefined) throw new Error(\`Invalid worker bundle tar entry: \${entryPath}\`);
			const hash = createHash("sha256");
			let size = 0;
			for await (const chunk of entry.body) {
				size += chunk.byteLength;
				hash.update(chunk);
			}
			if (size !== entry.size) throw new Error(\`Invalid worker bundle tar entry: \${entryPath}\`);
			manifest.push({ path: entryPath, mode: process.platform === "win32" ? 448 : entry.mode, size, sha256: hash.digest("hex") });
		}
	});
	return manifest.toSorted((left, right) => compareWorkerBundlePaths(left.path, right.path));
}`;

const workerSource = await readFile(worker, "utf8");
const oldManifest = /async function readWorkerBundleArchiveManifest\(tarballPath, limits\) \{[\s\S]*?^\}/m;
const original = workerSource.match(oldManifest)?.[0];
if (!original) throw new Error("OpenClaw's worker bundle manifest reader is missing");
const patchedWorker = replaceOnce(workerSource, original, readManifest);

// Await body reads before Tar 8 advances to the next entry.
const backupSource = await readFile(backup, "utf8");
const patchedBackup = replaceOnce(
  backupSource,
  'onReadEntry: (entry) => {\n\t\t\tmanifestContentPromise = Promise.resolve(backupManifestSizeError(entry.size) ?? entry.concat().catch((error) => toStringifiedError(error)));',
  'onEntry: async (entry) => {\n\t\t\tmanifestContentPromise = backupManifestSizeError(entry.size) ?? await entry.bytes().then((bytes) => Buffer.from(bytes), toStringifiedError);',
);

await writeFile(worker, patchedWorker);
await writeFile(backup, patchedBackup);
