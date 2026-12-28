// Runs in the VM, see run.sh.
import { finish } from "./lib.mjs";
await import("./wrappers.mjs");
await import("./journey.mjs");
finish();
