INSERT INTO public.r (id, a) VALUES (21, 3);
DO $$ BEGIN
    IF (SELECT array_agg(b ORDER BY id) FROM public.r) <> '{21,15,27}' THEN
        RAISE EXCEPTION 'the values are not those of the expressions';
    END IF;
END $$;
