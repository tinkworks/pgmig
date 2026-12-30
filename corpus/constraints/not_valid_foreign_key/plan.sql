ALTER TABLE public.c ADD CONSTRAINT c_pid_fkey FOREIGN KEY (pid) REFERENCES public.p(id) NOT VALID;
-- Runs outside a transaction: the scan must not hold the lock that added the constraint.
-- pgmig:notx
ALTER TABLE public.c VALIDATE CONSTRAINT c_pid_fkey;
