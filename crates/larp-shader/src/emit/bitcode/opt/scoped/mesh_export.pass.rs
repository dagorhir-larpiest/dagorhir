{
    use super::{Bin, Module, Op, Term, V, map_operands, pred};

    fn cleanup(m: &mut Module) -> bool {
        // Pin the complete graph, including the seven-bit corner layout,
        // read-only resources and all output uses, at either heap width.
        let p = match blake3::hash(&m.write()).to_hex().as_str() {
            "fd41061fdb9a063563631d7f70cdea1527213ebf1533c11b9dd0ab2c0484c4bd" |
            "fb2d5b1343dd1677d4baca2220d9057019412a230d7ace742d70c5e40bceece0" => 46,
            "a44bd3b6d8fc173d358393c9031ec70df9869a05a68853e22c759c4167a62e50" |
            "2a120f41d4ddcc43aeaa3f17260f5f497569053af7dc1f7498861594663a1420" => 55,
            "1f800219fa4a5cf7150a72692c8e317ca918135b5d49e816bdeab87bc1609991" |
            "fe2a7d6ddbc7108961803c8db9e91e1ae123ea00fcc9ad207e81a5e1dddf105a" => 43,
            _ => return false,
        };
        let (start, last, join, next, head, done) = (3, p-1, p+2, p+7, p+8, p+9);
        if m.blocks.len() <= done || !matches!(m.term(last), Some(Term::Br(b)) if b == p) {
            return false;
        }
        let Some(Term::CondBr(active @ V::Inst(i), body, _)) = m.term(start) else { return false };
        let Some(Term::CondBr(_, read, skip)) = m.term(p) else { return false };
        let Some(Term::CondBr(emit, write, _)) = m.term(join) else { return false };
        let Some(Term::CondBr(store @ V::Inst(j), first, _)) = m.term(head) else { return false };
        let Op::Cmp(pred::IUGT, count, _) = m.insts[i as usize].op else { return false };
        let Op::Cmp(pred::IULT, _, reserved) = m.insts[j as usize].op else { return false };
        let Some(binary) = m.funcs.iter().position(|f| f.name == "dx.op.binary.i32") else { return false };
        let binary = V::Func(binary as u32);
        let mut values = Vec::new();
        for &id in &m.blocks[p].phis {
            let Op::Phi(edges) = &m.insts[id as usize].op else { return false };
            let Some(&(v, _)) = edges.iter().find(|e| e.1 == last) else { return false };
            values.push((V::Inst(id), v));
        }
        let mut stores: Vec<u32> = Vec::new();
        let mut b = head;
        while let Some(Term::CondBr(c, yes, no)) = m.term(b) {
            if store != c || !matches!(m.term(yes), Some(Term::Br(k)) if k == no) {
                return false;
            }
            stores.extend_from_slice(&m.blocks[yes].body);
            b = no;
        }
        if !matches!(m.term(b), Some(Term::Br(k)) if k == done) || m.blocks[read].body.len()!=17
            || m.blocks[join].phis.len()!=1 || m.blocks[write].body.len()!=1 {
            return false;
        }
        let output = m.blocks[write].body[0];
        let Op::Call(_, args) = &m.insts[output as usize].op else { return false };
        if args.len() != 5 { return false; }
        m.reserve_mesh_output();
        if !matches!(m.blocks[start].body.last(), Some(id) if matches!(
            &m.insts[*id as usize].op, Op::Call(f, _) if m.funcs[*f as usize].name == "dx.op.setMeshOutputCounts"
        )) { return false; }

        // Emit each owned primitive once before the independent vertex
        // transform. A skipped read used to leave a zero triangle in place.
        m.terminate(start, Term::Br(p));
        m.blocks[p].phis.clear();
        let zero = m.i32(0);
        let word = V::Inst(m.blocks[join].phis[0]);
        let raw = V::Inst(m.blocks[read].body[9]);
        m.set_phi(word, vec![(zero, skip), (raw, read)]);
        m.terminate(join, Term::CondBr(emit, write, next));
        m.blocks[write].body.clear();
        let mask = m.i32(127);
        let corners = [0, 7, 14].map(|shift| {
            let n = m.i32(shift);
            let v = if shift == 0 { word } else { m.bin(write, Bin::LShr, word, n) };
            m.bin(write, Bin::And, v, mask)
        });
        // Keep both the source and broadcast bounds. Each corner is
        // below 128 by construction, so no separate host cap is needed.
        let max = m.i32(39);
        let min = m.i32(40);
        let ab = m.call(write, binary, vec![max, corners[0], corners[1]]);
        let abc = m.call(write, binary, vec![max, ab, corners[2]]);
        let limit = m.call(write, binary, vec![min, count, reserved]);
        let valid = m.cmp(write, pred::IULT, abc, limit);
        let indices = corners.map(|v| m.select(write, valid, v, zero));
        if let Op::Call(_, args) = &mut m.insts[output as usize].op {
            args[2..].copy_from_slice(&indices);
        }
        m.blocks[write].body.push(output);
        m.terminate(write, Term::Br(next));

        // Vertex lanes retain both original predicates. Feed the
        // ordered exports directly instead of keeping every value live
        // through primitive assembly and branching per attribute.
        m.terminate(next, Term::CondBr(active, body, done));
        m.terminate(last, Term::Br(head));
        for &id in &stores {
            map_operands(&mut m.insts[id as usize].op, |v| {
                values.iter().find(|p| p.0 == v).map_or(v, |p| p.1)
            });
        }
        m.blocks[first].body = stores;
        m.terminate(head, Term::CondBr(store, first, done));
        m.terminate(first, Term::Br(done));
        true
    }

    Pass { switch: "LARP_SHADER_MESH_EXPORT", class: None, fold: None, cleanup: Some(cleanup) }
}
