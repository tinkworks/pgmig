CREATE TABLE t (id int CONSTRAINT id_required NOT NULL, note text CONSTRAINT note_required NOT NULL, "New" int DEFAULT 1 CONSTRAINT "New required" NOT NULL);
CREATE TABLE u (id int CONSTRAINT u_required NOT NULL, other int NOT NULL);
