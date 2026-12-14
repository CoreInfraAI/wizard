import { StateNotice } from "../components/ui/StateNotice";
import { configurationUpdatedNotice } from "./agent_status";

export function AgentRestartNotice() {
  return <StateNotice tone="warning">{configurationUpdatedNotice}</StateNotice>;
}
