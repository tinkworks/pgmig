ALTER TABLE public.t ADD CONSTRAINT t_x_check CHECK ((x > 0)) NOT VALID;
-- Runs outside a transaction: the scan must not hold the lock that added the constraint.
-- pgmig:notx
ALTER TABLE public.t VALIDATE CONSTRAINT t_x_check;
