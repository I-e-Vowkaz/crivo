-- O que o review automático precisa saber do PR.
-- external: aberto de um fork, em repositório público, por quem não é membro. Só revisa com um clique.
-- draft: rascunho no provedor.
ALTER TABLE pull_requests ADD COLUMN external INTEGER NOT NULL DEFAULT 0 CHECK (external IN (0, 1));
ALTER TABLE pull_requests ADD COLUMN draft INTEGER NOT NULL DEFAULT 0 CHECK (draft IN (0, 1));
