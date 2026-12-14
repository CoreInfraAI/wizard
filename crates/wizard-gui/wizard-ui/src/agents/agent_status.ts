import { agentNeedsRestart, hasAgentDetectionError, type AgentId, type AgentStates } from "./agents_state";

export const configurationUpdatedNotice = "Обновлена конфигурация. Требуется перезапуск агента.";

type AgentStatus = {
  label: string;
  color: "amber" | "green" | "zinc";
  actionRequired: boolean;
  title?: string;
};

// Navigation and the agent manager share the same status and its priority.
export function getAgentStatus(detection: AgentStates[AgentId]): AgentStatus {
  if (hasAgentDetectionError(detection)) {
    return { label: "Не удалось проверить", color: "amber", actionRequired: true };
  }
  if (detection.status !== "found") {
    return { label: "Не установлен", color: "zinc", actionRequired: false };
  }
  if (agentNeedsRestart(detection)) {
    return { label: "Требуется перезапуск", color: "amber", actionRequired: true, title: configurationUpdatedNotice };
  }
  const { data } = detection;
  if (("proxy_needs_apply" in data && data.proxy_needs_apply) ||
      ("configuration_needs_apply" in data && data.configuration_needs_apply) ||
      ("media_needs_apply" in data && data.media_needs_apply)) {
    return { label: "Требует настройки", color: "amber", actionRequired: true };
  }
  return data.routing_mode === "disabled"
    ? { label: "Без CoreInfra", color: "zinc", actionRequired: false }
    : { label: "CoreInfra AI Hub", color: "green", actionRequired: false };
}
