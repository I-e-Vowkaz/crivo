//! Agendador por task: janela de silêncio e geração.
//!
//! Cada evento de uma task sobe a geração dela. Quem espera a janela só segue
//! se, ao fim dela, a sua geração ainda é a atual (nenhum evento novo chegou).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;

#[derive(Clone)]
pub struct Scheduler {
    window: Duration,
    generations: Arc<Mutex<HashMap<String, u64>>>,
    /// Fechado na parada do `serve`: ninguém mais segue.
    closed: Arc<AtomicBool>,
    wake: Arc<Notify>,
}

impl Scheduler {
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            generations: Arc::new(Mutex::new(HashMap::new())),
            closed: Arc::new(AtomicBool::new(false)),
            wake: Arc::new(Notify::new()),
        }
    }

    /// Registra um evento da task e devolve a nova geração.
    pub fn touch(&self, key: &str) -> u64 {
        let mut map = self.generations.lock().unwrap_or_else(|e| e.into_inner());
        let g = map.entry(key.to_string()).or_insert(0);
        *g += 1;
        *g
    }

    /// Espera a janela; `true` só se nenhum evento novo chegou nesse tempo. Com o agendador
    /// fechado, ou a geração já ultrapassada, `false` na hora.
    pub async fn settled(&self, key: &str, generation: u64) -> bool {
        let woken = self.wake.notified();
        tokio::pin!(woken);
        woken.as_mut().enable();
        if !self.is_current(key, generation) {
            return false;
        }
        tokio::select! {
            _ = tokio::time::sleep(self.window) => self.is_current(key, generation),
            _ = woken => false,
        }
    }

    /// Parada do `serve`: acorda quem espera a janela e nenhuma geração volta a ser atual, então
    /// nenhuma rodada começa review novo nem publica.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.wake.notify_waiters();
    }

    pub fn is_current(&self, key: &str, generation: u64) -> bool {
        if self.closed.load(Ordering::SeqCst) {
            return false;
        }
        let map = self.generations.lock().unwrap_or_else(|e| e.into_inner());
        map.get(key).copied() == Some(generation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: Duration = Duration::from_secs(15);

    #[tokio::test(start_paused = true)]
    async fn evento_unico_assenta_depois_da_janela() {
        let s = Scheduler::new(W);
        let g = s.touch("PROJ-1");
        let t0 = tokio::time::Instant::now();
        assert!(s.settled("PROJ-1", g).await);
        assert_eq!(t0.elapsed(), W, "espera a janela inteira, nem mais nem menos");
    }

    #[tokio::test(start_paused = true)]
    async fn geracao_ja_velha_desiste_sem_esperar_a_janela() {
        let s = Scheduler::new(W);
        let g = s.touch("PROJ-1");
        s.touch("PROJ-1");
        let t0 = tokio::time::Instant::now();
        assert!(!s.settled("PROJ-1", g).await);
        assert_eq!(t0.elapsed(), Duration::ZERO, "saiu antes de dormir");
    }

    #[tokio::test(start_paused = true)]
    async fn rajada_so_a_ultima_geracao_assenta() {
        let s = Scheduler::new(W);
        let mut tasks = Vec::new();
        for _ in 0..3 {
            let g = s.touch("PROJ-1");
            let s2 = s.clone();
            tasks.push(tokio::spawn(async move { s2.settled("PROJ-1", g).await }));
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        let r: Vec<bool> = futures_join(tasks).await;
        assert_eq!(r, vec![false, false, true]);
    }

    async fn futures_join(tasks: Vec<tokio::task::JoinHandle<bool>>) -> Vec<bool> {
        let mut out = Vec::new();
        for t in tasks {
            out.push(t.await.unwrap());
        }
        out
    }

    #[tokio::test(start_paused = true)]
    async fn tasks_diferentes_sao_independentes() {
        let s = Scheduler::new(W);
        let a = s.touch("A");
        let b = s.touch("B");
        assert_eq!(a, 1);
        assert_eq!(b, 1);
        assert!(s.settled("A", a).await);
        assert!(s.is_current("B", b));
    }

    #[tokio::test(start_paused = true)]
    async fn is_current_falso_depois_de_novo_touch() {
        let s = Scheduler::new(W);
        let g = s.touch("A");
        assert!(s.is_current("A", g));
        let g2 = s.touch("A");
        assert!(g2 > g);
        assert!(!s.is_current("A", g));
        assert!(s.is_current("A", g2));
    }

    #[tokio::test(start_paused = true)]
    async fn close_acorda_quem_espera_e_nada_mais_e_atual() {
        let s = Scheduler::new(W);
        let g = s.touch("A");
        let s2 = s.clone();
        let waiting = tokio::spawn(async move { s2.settled("A", g).await });
        tokio::time::sleep(Duration::from_secs(1)).await;
        let t0 = tokio::time::Instant::now();
        s.close();
        assert!(!waiting.await.unwrap(), "quem esperava a janela desiste");
        assert!(t0.elapsed() < Duration::from_secs(1), "sem esperar o resto da janela");
        assert!(!s.is_current("A", g));
        // evento que chega depois de fechar também não segue
        let g2 = s.touch("B");
        assert!(!s.is_current("B", g2));
        assert!(!s.settled("B", g2).await);
    }
}
