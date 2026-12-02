import app.graph.VertexCover;
import java.util.*;
public class VertexCoverControls {
 public static void main(String[] args) {
 int graphs=0,nonoptimal=0,maxExcess=0;boolean mutated=false;
 for(int mask=0;mask<1024;mask++) {
 ArrayList<int[]> es=new ArrayList<>();int bit=0;
 for(int i=0;i<5;i++)for(int j=i+1;j<5;j++,bit++)if((mask&(1<<bit))!=0)es.add(new int[]{j,i});
 int[][] edges=es.toArray(new int[0][]); int[] cover=VertexCover.approxMinVertexCover(edges);
 Set<Integer> chosen=new HashSet<>();for(int v:cover)chosen.add(v);
 for(int[] edge:edges)if(!chosen.contains(edge[0])&&!chosen.contains(edge[1]))throw new AssertionError("uncovered "+mask);
 int optimum=5;for(int subset=0;subset<32;subset++){boolean ok=true;for(int[] e:edges)if((subset&(1<<e[0]))==0&&(subset&(1<<e[1]))==0)ok=false;if(ok)optimum=Math.min(optimum,Integer.bitCount(subset));}
 if(cover.length>optimum){nonoptimal++;maxExcess=Math.max(maxExcess,cover.length-optimum);}
 if(edges.length>1&&edges[0][0]<edges[0][1])mutated=true;
 graphs++;
 }
 System.out.println("{\"graphs\":"+graphs+",\"valid_covers\":"+graphs+",\"nonoptimal\":"+nonoptimal+",\"max_excess\":"+maxExcess+",\"caller_edges_mutated\":"+mutated+"}");
 }
}
