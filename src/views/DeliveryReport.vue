<script setup lang="ts">
// O relato do agente: o que o PR fez, contra o que o card pediu, e os achados por risco.
import type { CodeRef, DeliveryStatus, RiskLevel, Run } from "../api";

defineProps<{ run: Run; copied: boolean }>();
const emit = defineEmits<{ copy: []; go: [seq: number] }>();

const statusStamp: Record<DeliveryStatus, { text: string; tone: string }> = {
  entregue: { text: "Entregue", tone: "ok" },
  parcial: { text: "Parcial", tone: "mid" },
  diferente: { text: "Diferente", tone: "al" },
  faltando: { text: "Faltando", tone: "al" },
  nao_verificavel: { text: "Não verificável", tone: "mid" },
};
const riskStamp: Record<RiskLevel, { text: string; tone: string }> = {
  critico: { text: "Crítico", tone: "al" },
  alto: { text: "Alto", tone: "al" },
  medio: { text: "Médio", tone: "mid" },
  baixo: { text: "Baixo", tone: "mid" },
};
const refs = (list: CodeRef[]) => list.map((r) => `${r.file}:${r.line}`).join(" ");
</script>

<template>
  <template v-if="run.delivery">
    <h3 class="with-action">
      <span>O que o PR entrega</span>
      <button class="secondary small-btn" @click="emit('copy')">{{ copied ? "Copiado ✓" : "Copiar relato" }}</button>
    </h3>
    <p v-if="run.delivery.status === 'failed'" class="msg warn">O relato da entrega falhou; veja o log.</p>
    <template v-else>
      <p>{{ run.delivery.summary }}</p>
      <ul v-if="run.delivery.changes.length">
        <li v-for="(c, i) in run.delivery.changes" :key="i">
          <strong>{{ c.title }}</strong
          >: {{ c.detail }} <code v-if="c.refs.length" class="muted">{{ refs(c.refs) }}</code>
        </li>
      </ul>
      <table v-if="run.delivery.comparison.length" class="usage-table">
        <thead>
          <tr>
            <th>Pedido ({{ run.delivery.card_key ?? "descrição do PR" }})</th>
            <th>Situação</th>
            <th>O que o PR fez</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="(c, i) in run.delivery.comparison" :key="i">
            <td>{{ c.requested }}</td>
            <td><span :class="['stamp', statusStamp[c.status].tone]">{{ statusStamp[c.status].text }}</span></td>
            <td>{{ c.delivered }} <code v-if="c.refs.length" class="muted">{{ refs(c.refs) }}</code></td>
          </tr>
        </tbody>
      </table>
      <template v-if="run.delivery.extras.length">
        <p class="muted small">Fora do pedido:</p>
        <ul>
          <li v-for="(e, i) in run.delivery.extras" :key="i">{{ e }}</li>
        </ul>
      </template>
      <p v-if="run.delivery.note" class="muted small">Não conferido: {{ run.delivery.note }}</p>
    </template>
  </template>

  <template v-if="run.risks.length">
    <h3>Achados por risco ({{ run.risks.length }})</h3>
    <table class="usage-table">
      <thead>
        <tr><th>Achado</th><th>Título</th><th>Risco</th></tr>
      </thead>
      <tbody>
        <tr v-for="r in run.risks" :key="r.seq">
          <td><button class="link" @click="emit('go', r.seq)">F{{ r.seq }}</button></td>
          <td>{{ r.title }}</td>
          <td><span :class="['stamp', riskStamp[r.risk].tone]">{{ riskStamp[r.risk].text }}</span></td>
        </tr>
      </tbody>
    </table>
  </template>
</template>
