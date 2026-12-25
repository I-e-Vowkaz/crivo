// Pipeline do review em diagrama: cada agente aceso (rodou), apagado (não rodou, por regra ou
// porque a etapa anterior parou), em andamento ou em laranja (falhou), a partir do que a execução
// gravou: status, quality_status, audit_status, rc_status e as chamadas ao Claude.

import type { Run, RunCall } from "./api";

export type NodeState = "on" | "off" | "run" | "fail";

export interface PipeNode {
  key: string;
  name: string;
  state: NodeState;
  detail: string;
}

const callOf = (run: Run, name: string): RunCall | undefined => [...run.calls].reverse().find((c) => c.name === name);
const callState = (c: RunCall | undefined): NodeState | null =>
  !c ? null : c.status === "completed" ? "on" : c.status === "cancelled" ? "off" : "fail";
const callText = (c: RunCall) => (c.status === "cancelled" ? "cancelado" : c.status === "timed_out" ? "tempo esgotado" : "falhou");
const stageIs = (run: Run, word: string) => run.status === "running" && (run.stage ?? "").includes(word);
/** Status de etapa ('running') que ficou gravado numa execução que já terminou (cancelada,
 * falhou no meio ou o app fechou): a etapa foi interrompida. */
const live = (run: Run, status: string | null) => (status === "running" && run.status !== "running" ? "interrupted" : status);

/** Etapa → palavra da faixa e frase da peneira. O pedido de mudanças vem antes: a etapa dele também diz "validando". */
const SCENES: [part: string, word: string, text: string][] = [
  ["pedido de mudanças", "検討中", "Sonnet decidindo o que vale pedir no PR..."],
  ["validando", "確認中", "Conferindo se cada achado existe mesmo na linha..."],
  ["Haiku procurando", "探索中", "Haiku catando o que dá para melhorar..."],
  ["nota às melhorias", "採点中", "O juiz está dando nota às melhorias..."],
  ["Opus auditando", "監査中", "Opus passando os bugs na malha fina..."],
  ["critérios do card", "照合中", "Conferindo o que o card pediu..."],
  ["relatando a entrega", "報告中", "Escrevendo o relato da entrega..."],
];

/** O que a peneira mostra na etapa atual; sem texto, ela usa as próprias mensagens. */
export function sceneStage(stage: string | null, held: number): { word?: string; text?: string } {
  const found = SCENES.find(([part]) => stage?.includes(part));
  if (!found) return {};
  return { word: found[1], text: held ? `${found[2]} ${held} achado(s) na malha.` : found[2] };
}

export function pipelineNodes(run: Run): PipeNode[] {
  const bugs = run.findings.filter((f) => f.kind !== "melhoria");
  const improvements = run.findings.filter((f) => f.kind === "melhoria");
  const validated = run.findings.filter((f) => f.validation === "ok");
  const scored = improvements.filter((f) => f.score !== null);
  const audited = bugs.filter((f) => f.audit_decision);

  const sonnetCall = callOf(run, "review-sonnet");
  // sem a chamada gravada: execução antiga (conta pelos achados) ou parou antes do Sonnet
  const sonnetState: NodeState = stageIs(run, "Sonnet revisando")
    ? "run"
    : (callState(sonnetCall) ?? (run.findings.length || run.status === "completed" ? "on" : "off"));
  const sonnet: PipeNode = {
    key: "sonnet",
    name: "Sonnet",
    state: sonnetState,
    detail:
      sonnetState === "run"
        ? "revisando…"
        : sonnetCall && sonnetCall.status !== "completed"
          ? callText(sonnetCall)
          : sonnetState === "off"
            ? "não chegou a rodar"
            : run.status === "running" && !run.findings.length
              ? "concluído"
              : `${bugs.length} achado(s)`,
  };

  const validation: PipeNode = {
    key: "validation",
    name: "Validação",
    state: stageIs(run, "validando") ? "run" : run.findings.length || run.status === "completed" ? "on" : "off",
    detail: run.findings.length ? `${validated.length} de ${run.findings.length} ok` : run.status === "completed" ? "nada a validar" : "—",
  };

  const q = stageIs(run, "Haiku procurando") ? "running" : live(run, run.quality_status);
  const haiku: PipeNode = {
    key: "haiku",
    name: "Haiku",
    state: q === "running" ? "run" : q === "completed" ? "on" : q === "failed" || q === "interrupted" ? "fail" : "off",
    detail:
      q === "running"
        ? "procurando…"
        : q === "completed"
          ? `${improvements.length} melhoria(s)`
          : q === "failed"
            ? "falhou: segue só com bugs"
            : q === "interrupted"
              ? "interrompido"
              : q === "cancelled"
                ? "cancelado"
                : "não rodou",
  };

  const judgeCall = callOf(run, "judge-sonnet");
  const judge: PipeNode = {
    key: "judge",
    name: "Juiz",
    state: stageIs(run, "nota às melhorias") ? "run" : callState(judgeCall) ?? (scored.length ? "on" : "off"),
    detail: stageIs(run, "nota às melhorias")
      ? "dando nota…"
      : judgeCall && judgeCall.status !== "completed"
        ? `${callText(judgeCall)}: melhorias sem nota`
        : scored.length
          ? `${scored.length} nota(s)`
          : improvements.length
            ? "sem nota"
            : "sem melhorias",
  };

  const a = stageIs(run, "Opus auditando") ? "running" : live(run, run.audit_status);
  const opus: PipeNode = {
    key: "opus",
    name: "Opus",
    state: a === "running" ? "run" : a === "completed" ? "on" : a === "failed" || a === "interrupted" ? "fail" : "off",
    detail:
      a === "running"
        ? "auditando…"
        : a === "completed"
          ? `${audited.length} auditado(s)`
          : a === "failed"
            ? "falhou"
            : a === "interrupted"
              ? "interrompido"
              : a === "cancelled"
                ? "cancelado"
                : a === "not_needed"
                  ? "sem bugs válidos"
                  : "não rodou",
  };

  const cardCall = callOf(run, "card-check-sonnet");
  const met = run.card_check?.criteria.filter((c) => c.status === "atendido").length ?? 0;
  // a execução parou no meio da etapa (cancelada ou o app fechou) sem gravar o card-check.json
  const cardCut = run.status !== "running" && !run.card_check && !cardCall && (run.stage ?? "").includes("critérios do card");
  const card: PipeNode = {
    key: "card",
    name: "Critérios",
    state: stageIs(run, "critérios do card")
      ? "run"
      : run.card_check?.status === "failed" || cardCut
        ? "fail"
        : (callState(cardCall) ?? (run.card_check ? "on" : "off")),
    detail: stageIs(run, "critérios do card")
      ? "conferindo…"
      : cardCall && cardCall.status !== "completed"
        ? callText(cardCall)
        : run.card_check?.status === "failed"
          ? "falhou"
          : cardCut
            ? "interrompido"
            : run.card_check
              ? `${met} de ${run.card_check.criteria.length} atendido(s)`
              : run.card_key
                ? "não rodou"
                : "sem card",
  };

  const reportCall = callOf(run, "delivery-sonnet");
  const asked = run.delivery?.comparison ?? [];
  const reporting = stageIs(run, "relatando a entrega");
  const report: PipeNode = {
    key: "delivery",
    name: "Entrega",
    state: reporting ? "run" : run.delivery?.status === "failed" ? "fail" : (callState(reportCall) ?? "off"),
    detail: reporting
      ? "relatando…"
      : reportCall && reportCall.status !== "completed"
        ? callText(reportCall)
        : run.delivery?.status === "failed"
          ? "falhou"
          : run.delivery
            ? `${asked.filter((i) => i.status === "entregue").length} de ${asked.length} entregue(s)`
            : "não rodou",
  };

  const nodes = [sonnet, validation, haiku, judge, opus, card, report];
  // pedido de mudanças: só em PR do GitHub (nulo quando não se aplica)
  const r = stageIs(run, "pedido de mudanças") ? "running" : live(run, run.rc_status);
  if (r) {
    const count = (d: string) => run.findings.filter((f) => f.rc_decision === d).length;
    nodes.push({
      key: "rc",
      name: "RC",
      state: r === "running" ? "run" : r === "completed" ? "on" : r === "failed" || r === "interrupted" ? "fail" : "off",
      detail:
        r === "running"
          ? "validando…"
          : r === "completed"
            ? `${count("bloqueante")} bloqueante(s), ${count("sugestao")} sugestão(ões)`
            : r === "failed"
              ? "falhou: use a seleção manual"
              : r === "interrupted"
                ? "interrompido"
                : r === "not_needed"
                  ? "nada a pedir"
                  : "cancelado",
    });
  }
  return nodes;
}
