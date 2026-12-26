-- Publicação automática que falta: o receptor marca o review ao começar, e a varredura publica o que
-- terminou e não saiu (serve reiniciado, provedor fora do ar, rodada trocada por outra da mesma task).
-- publish_state: nulo (só publica com clique), pending ou done. publish_tries: tentativas que falharam.
ALTER TABLE review_runs ADD COLUMN publish_state TEXT CHECK (publish_state IN ('pending', 'done'));
ALTER TABLE review_runs ADD COLUMN publish_tries INTEGER NOT NULL DEFAULT 0;
