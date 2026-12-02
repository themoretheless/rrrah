import hash.HashUtils;
import java.util.Random;
public class HashUtilsControls {
 public static void main(String[] args) {
  Random r=new Random(403404L);
  for(int i=0;i<10000;i++){long a=r.nextLong(),b=r.nextLong();if(HashUtils.hammingDistance(new long[]{a},new long[]{b})!=Long.bitCount(a^b))throw new AssertionError();}
  boolean rejected=false;try{HashUtils.hammingDistance(new long[1],new long[2]);}catch(IllegalArgumentException e){rejected=true;}if(!rejected)throw new AssertionError();
  double observed=HashUtils.euclideanF32Distance(new float[]{Float.MAX_VALUE},new float[]{-Float.MAX_VALUE});
  double reference=(double)Float.MAX_VALUE-(-((double)Float.MAX_VALUE));
  if(!Double.isInfinite(observed)||!Double.isFinite(reference))throw new AssertionError();
  System.out.println("hamming_cases=10000; unequal_lengths_rejected=true; f32_observed="+observed+"; double_reference="+reference);
 }
}