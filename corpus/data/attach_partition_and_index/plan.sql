UPDATE public.codes SET label = 'one' WHERE id = '1';
INSERT INTO public.codes (id, label) VALUES
    ('2', 'two');
CREATE INDEX codes_label ON public.codes USING btree (label);
ALTER TABLE public.codes ATTACH PARTITION public.codes_high FOR VALUES FROM (10) TO (20);
