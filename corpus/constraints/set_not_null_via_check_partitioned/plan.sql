ALTER TABLE public.p ADD CONSTRAINT pgmig_not_null_x CHECK (x IS NOT NULL) NOT VALID;
-- Runs outside a transaction: the scan must not hold the lock that added the constraint.
-- pgmig:notx
ALTER TABLE public.p VALIDATE CONSTRAINT pgmig_not_null_x;
ALTER TABLE public.p ALTER COLUMN x SET NOT NULL;
ALTER TABLE public.p DROP CONSTRAINT pgmig_not_null_x;
