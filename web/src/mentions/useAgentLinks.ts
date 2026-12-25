import { useMemo } from "react";
import { useQuery } from "@tanstack/react-query";
import { agentBarQuery } from "@/api/agentBar";
import { areasQuery } from "@/api/queries";
import {
  agentLinksOf,
  NO_AGENT_LINKS,
  type AgentLinks,
} from "@/features/board/agentLink";

/** Where each agent's name leads, from the cached agents and areas. With no slug nothing is read. */
export function useAgentLinks(slug: string | null): AgentLinks {
  const agents = useQuery({
    ...agentBarQuery(slug ?? ""),
    enabled: slug !== null,
  });
  const areas = useQuery({
    ...areasQuery(slug ?? ""),
    enabled: slug !== null,
  });
  const links = useMemo(
    () => agentLinksOf(areas.data, agents.data),
    [areas.data, agents.data],
  );
  return slug === null ? NO_AGENT_LINKS : links;
}
