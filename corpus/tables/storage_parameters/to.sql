CREATE TABLE public.t (id int) WITH (fillfactor = 90, autovacuum_enabled = true, autovacuum_vacuum_threshold = 50);
CREATE TABLE public.u (id int);
CREATE TABLE public.v (id int) WITH (fillfactor = 70);
CREATE TABLE public.w (id int) WITH (fillfactor = 60);
