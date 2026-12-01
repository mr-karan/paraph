import { defineStore } from "pinia";
import { ref } from "vue";
import { listTeams, type TeamSummary } from "../api/client";

export const useTeamsStore = defineStore("teams", () => {
  const mine = ref<TeamSummary[]>([]);
  let inFlight: Promise<void> | undefined;

  function refresh(): Promise<void> {
    if (inFlight) return inFlight;
    const request = listTeams({ scope: "mine" }).then((teams) => {
      if (inFlight !== request) return;
      mine.value = teams;
    }).finally(() => {
      if (inFlight === request) inFlight = undefined;
    });
    inFlight = request;
    return request;
  }

  function reset() {
    inFlight = undefined;
    mine.value = [];
  }

  return { mine, refresh, reset };
});
