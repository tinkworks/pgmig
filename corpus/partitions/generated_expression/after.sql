DO $$ BEGIN
    IF (SELECT b FROM public.p_1) <> 9 OR (SELECT b FROM public.p_2) <> 15 THEN
        RAISE EXCEPTION 'the values are not those of the expressions';
    END IF;
END $$;
