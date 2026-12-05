//! Candidate SP extra-target selection: original table order, f32 stored
//! total subtraction, without replacement, then ascending Party indexes.
use dd_rng_exact::trace::{Call, TracedStreams};

const EXTRA_THRESHOLD:f32=f32::from_bits(0x38d1b717); // Linux VA180104c / Windows RVAeb9e94.

/// SelectTargetIndexes adds each desire's local value and epsilon BEFORE
/// adding the previously accumulated value (Windows582be0, Linuxf4beb0).
pub(crate) fn accumulate(global:&mut [f32],local:&[f32])->Result<(),String>{
    if global.len()!=local.len() || global.iter().chain(local).any(|n|!n.is_finite()) {
        return Err("无法预测: invalid Monster target desire accumulation".into());
    }
    for (sum,value) in global.iter_mut().zip(local) {
        *sum=(*value+EXTRA_THRESHOLD)+*sum;
        if !sum.is_finite(){return Err("无法预测: Monster target weight overflow".into())}
    }
    Ok(())
}

fn table(weights:&[f32])->Result<(Vec<(usize,f32)>,f32),String>{
    if weights.iter().any(|w|!w.is_finite()){return Err("无法预测: nonfinite Monster extra-target weights".into())}
    let mut total=0.0f32;
    let entries=weights.iter().copied().enumerate().filter(|(_,w)|*w>EXTRA_THRESHOLD)
        .map(|entry|{total+=entry.1;entry}).collect::<Vec<_>>();
    if !total.is_finite(){return Err("无法预测: invalid Monster extra-target table".into())}
    Ok((entries,total))
}

fn remove_choice(entries:&mut Vec<(usize,f32)>,total:&mut f32,roll:f32)->Result<usize,String>{
    if entries.is_empty()||!roll.is_finite()||!(0.0..=1.0).contains(&roll){return Err("无法预测: invalid Monster extra-target selection".into())}
    let sample=*total*roll;
    let mut cumulative=0.0f32;let mut chosen=entries.len()-1;
    for (at,(_,weight)) in entries.iter().enumerate(){
        cumulative+=*weight;
        if cumulative>sample{chosen=at;break}
    }
    let (index,weight)=entries.remove(chosen);
    // Do not recompute the remaining sum: native RandomTable::Remove keeps
    // the stored rounded total and subtracts the selected original weight.
    *total-=weight;
    Ok(index)
}

pub(crate) fn without_replacement(
    rng: &mut TracedStreams, weights: &[f32], count: usize,
) -> Result<Vec<usize>, String> {
    let (mut entries,mut total)=table(weights)?;let mut selected=vec![];
    for _ in 0..count.min(entries.len()) {
        let roll=rng.draw("Battle","Monster extra target without replacement",Call::Uniform)?
            .parse::<f32>().map_err(|e|e.to_string())?;
        selected.push(remove_choice(&mut entries,&mut total,roll)?);
    }
    selected.sort_unstable();
    Ok(selected)
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn desire_epsilon_is_local_before_prior_sum(){
        let mut prior=[100_000_000.0f32];
        accumulate(&mut prior,&[-100_000_000.0]).unwrap();
        // Adding epsilon after cancellation would produce epsilon instead.
        assert_eq!(prior,[0.0]);
    }
    #[test]
    fn zero_desire_targets_retain_the_native_nonzero_weight(){
        let mut weights=[0.0f32,0.0];
        accumulate(&mut weights,&[0.0,1.0]).unwrap();
        assert_eq!(weights[0].to_bits(),EXTRA_THRESHOLD.to_bits());
        assert_eq!(weights[1],1.0+EXTRA_THRESHOLD);
        assert!(weights[0]>0.0);
    }
    #[test]
    fn stored_total_subtraction_changes_the_second_choice(){
        let (mut entries,mut total)=table(&[33_554_432.0,1.0,1.0]).unwrap();
        assert_eq!(remove_choice(&mut entries,&mut total,0.5).unwrap(),0);
        assert_eq!(total,0.0);
        // Re-summing [1,1] would choose index2 at .75. Native subtraction
        // instead leaves zero, so its strict cumulative test chooses index1.
        assert_eq!(remove_choice(&mut entries,&mut total,0.75).unwrap(),1);
    }
    #[test]
    fn extra_threshold_is_strict_and_uniform_one_falls_back_to_last(){
        let above=f32::from_bits(EXTRA_THRESHOLD.to_bits()+1);
        let (entries,_)=table(&[0.0,EXTRA_THRESHOLD,above,1.0]).unwrap();
        assert_eq!(entries.iter().map(|e|e.0).collect::<Vec<_>>(),vec![2,3]);
        let (mut entries,mut total)=table(&[1.0,1.0]).unwrap();
        assert_eq!(remove_choice(&mut entries,&mut total,1.0).unwrap(),1);
    }

    #[test]
    fn oversized_target_request_draws_once_per_eligible_candidate() {
        let mut rng = TracedStreams::from_states([("Battle".into(), 31), ("Rules".into(), 47)].into()).unwrap();
        let selected = without_replacement(&mut rng, &[1.0, 0.0, 2.0, 1.0, 3.0], 256).unwrap();
        assert_eq!(selected, vec![0, 2, 3, 4]);
        assert_eq!(rng.message_count(), 4);
        assert_eq!(rng.snapshot()["Rules"], 47);

        let seeds = rng.snapshot();
        assert!(without_replacement(&mut rng, &[0.0, EXTRA_THRESHOLD], 256).unwrap().is_empty());
        assert_eq!(rng.snapshot(), seeds);
    }
}
