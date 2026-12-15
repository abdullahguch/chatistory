import { build } from "esbuild";
import { cp, mkdir, rm } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.dirname(fileURLToPath(import.meta.url));
const src = path.join(root, "src");
const outdir = path.join(root, "dist");
const platforms = [
  "chatgpt",
  "claude",
  "gemini",
  "grok",
  "deepseek",
  "mistral",
  "qwen",
  "kimi",
  "zai",
  "poe",
  "meta_ai",
  "copilot",
  "perplexity",
  "pi",
  "character_ai",
  "you_com",
];
const watch = process.argv.includes("--watch");

const shared = {
  bundle: true,
  target: "chrome116",
  logLevel: "info",
  sourcemap: false,
  minify: false,
  absWorkingDir: root,
  nodePaths: [path.join(root, "..", "node_modules")],
};

const builds = [
  {
    ...shared,
    entryPoints: [path.join(src, "background.ts")],
    outfile: path.join(outdir, "background.js"),
    format: "esm",
  },
  {
    ...shared,
    entryPoints: [path.join(src, "popup", "popup.ts")],
    outfile: path.join(outdir, "popup.js"),
    format: "iife",
  },
  ...platforms.flatMap((platform) => [
    {
      ...shared,
      entryPoints: [path.join(src, "content", `${platform}.ts`)],
      outfile: path.join(outdir, "content", `${platform}.js`),
      format: "iife",
    },
    {
      ...shared,
      entryPoints: [path.join(src, "content", `${platform}-main.ts`)],
      outfile: path.join(outdir, "content", `${platform}-main.js`),
      format: "iife",
    },
  ]),
];

async function copyStatic() {
  await cp(path.join(root, "manifest.json"), path.join(outdir, "manifest.json"));
  await cp(
    path.join(src, "popup", "popup.html"),
    path.join(outdir, "popup.html"),
  );
}

async function run() {
  await rm(outdir, { recursive: true, force: true });
  await mkdir(path.join(outdir, "content"), { recursive: true });
  await copyStatic();
  for (const options of builds) {
    if (watch) {
      void build(options).catch((error) => {
        console.error(error);
      });
    } else {
      await build(options);
    }
  }
  if (watch) {
    console.log("Watching extension sources; reload the unpacked extension after changes.");
  } else {
    console.log(`Built extension into ${path.relative(process.cwd(), outdir) || outdir}`);
  }
}

await run();
