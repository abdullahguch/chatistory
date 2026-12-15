import { characterAiAdapter } from "./adapters/character_ai";
import { installContentRelay } from "./relay";

export const PLATFORM = characterAiAdapter.platform;
installContentRelay(characterAiAdapter);
