INSERT INTO public.t (id, n) VALUES (3, 7);
DO $$ BEGIN
  IF (SELECT array_agg(g ORDER BY id) FROM public.v) <> ARRAY[2, 6, 8] THEN RAISE EXCEPTION 'the column has other values'; END IF;
END $$;
