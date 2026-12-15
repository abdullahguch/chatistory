import { geminiAdapter } from "./adapters/gemini";
import { installContentRelay } from "./relay";

export const PLATFORM = geminiAdapter.platform;
installContentRelay(geminiAdapter);
