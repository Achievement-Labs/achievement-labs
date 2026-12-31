// Identical workload built into Classic and a temporary copy of Native 0.5.0.
// No account or network work. The sample title is from the bundled catalogue.
fn extended(ui:&Labs){
    let mut out=File::create("extra.csv").unwrap();
    writeln!(out,"cycle,action,ms,private_MiB,ws_MiB,count").unwrap();
    for cycle in 0..4 {
        for action in ["catalogue","find","restore","open","stats","dlc","return"] {
            let start=Instant::now();
            match action{
                "catalogue"=>ui.invoke_navigate(3),
                "find"=>{ui.set_query("Forza".into());ui.invoke_change();},
                "restore"=>{ui.set_query("".into());ui.invoke_change();},
                "open"=>{ui.invoke_select_game("2030093255".into());assert_eq!(ui.get_facts().row_count(),164);},
                "stats"=>ui.invoke_show_tab(1),
                "dlc"=>ui.invoke_show_tab(4),
                "return"=>{ui.set_detail(false);ui.invoke_navigate(0);assert_eq!(ui.get_rows().row_count(),1476);},
                _=>unreachable!(),
            }
            let frame=ui.window().take_snapshot().unwrap();
            let elapsed=start.elapsed().as_secs_f64()*1000.;
            let (private,ws)=memory();
            assert_eq!((frame.width(),frame.height()),(1610,912));
            let count=if ui.get_detail(){ui.get_facts().row_count()}else{ui.get_rows().row_count()};
            if matches!(action,"catalogue"|"restore"){assert_eq!(count,14596);}
            writeln!(out,"{cycle},{action},{elapsed:.3},{private:.3},{ws:.3},{count}").unwrap();
            std::hint::black_box(frame);
        }
    }
    out.flush().unwrap();
    std::fs::write("done.txt","ok").unwrap();
}
