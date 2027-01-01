{
  for(m = 14, 30,
    my(step = 2^(m+2));
    for(k = 1, 500000,
      my(p = k * step + 1);
      if(ispseudoprime(p),
        if(Mod(2, p)^(2^m) == -1,
          print("GP_INFO | fermat_factor | m=", m, " | p=", p);
        );
      );
    );
    print("GP_PROGRESS | task=fermat_factors | m=", m);
  );
}
